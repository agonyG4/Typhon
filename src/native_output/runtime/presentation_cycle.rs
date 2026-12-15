use super::commit_timing::{
    logical_scene_changed, no_visual_change_completes_cycle, refreshed_published_state,
    reset_after_same_buffer, retire_logical_scene_generation,
};
use super::cycle::direct_fallback::{DirectFallbackReason, DirectFallbackTracker};
use super::frame::{
    NativeCursorOutputDisposition, NativeCursorPrimaryState, NativeRepaintInputs,
    cursor_output_disposition_for_primary_state, native_repaint_decision,
    update_cursor_output_arbitration,
};
use super::planner::{
    NativePresentationPath, NativePresentationPlanInput, cursor_primary_ordering_target,
    first_legal_boundary_target, fresh_composited_reactive_target, pacing_mode_for_target,
    pending_fixed_target_for_scanout,
    plan_native_presentation_path, plan_runtime_cursor_service_opportunity,
    plan_visual_target_for_budget, prepare_presentation_target, reactive_or_commit_timing_target,
    render_start_late_latch, update_late_latched_render_target,
};
use super::presentation_cursor::*;
use super::presentation_direct::{
    CompositedPrimaryAdmission, DirectPresentationInputs, composited_primary_admission,
    inspect_direct_presentation, interactive_visual_render_admission_allowed,
    log_prepared_primary_arbitration, suppress_composited_render_while_direct_pending,
    suppress_direct_render_ahead,
};
use super::presentation_metrics::{
    PipelineSchedulingDiagnostics, build_render_begin_fields, finish_no_primary_work,
    log_native_frame, log_output_pipeline_snapshot, note_same_buffer_suppressed,
};
use super::presentation_o1::{
    admission_observation_for_frame, new_render_ahead_required, observe_current_o1_opportunity,
    overlap_and_slack_for_current_opportunity, pipeline_service_estimate_for_prediction,
};
use super::presentation_pipeline::build_output_pipeline_snapshot_with_presented;
use super::presentation_protocol::{
    ProtocolCycleMetrics, complete_protocol_only_tick, log_no_visual_work,
    log_wait_for_presentation,
};
use super::presentation_transactions::{
    complete_immediate_output_transaction, register_primary_transaction,
};
use super::presentation_worker::*;
use super::*;
use crate::native_output::kms_worker::{
    KmsCommitTestPolicy, KmsCommitWorkerTransport, KmsTestOnlyPolicy,
};
use crate::native_output::presentation::trace::{
    DirectAdmissionTrace, PresentationTargetRejection,
};
use oblivion_one::compositor::FrameCallbackAdmission;
use oblivion_one::native::buffering::O1AdmissionObservation;
use oblivion_one::native::kms::KmsBackendKind;

#[allow(clippy::too_many_arguments)]
pub(super) fn complete_compatibility_no_visual_change(
    paint_outcome: NativePaintOutcome,
    server: &mut OwnCompositorServer,
    frame_scheduler: &mut NativeFrameScheduler,
    last_logical_scene_generation: &mut u64,
    scene_generation: u64,
    queued_redraw_requested: &mut bool,
    last_client_cursor_damage: &mut Option<NativeClientCursorDamageState>,
    last_software_cursor_damage: &mut Option<NativeDamageRect>,
    current_client_cursor_damage: Option<NativeClientCursorDamageState>,
    current_software_cursor_damage: Option<NativeDamageRect>,
) -> bool {
    if !matches!(paint_outcome, NativePaintOutcome::Skipped(_)) {
        return false;
    }

    frame_scheduler.note_immediate_completion();
    let batch_id = server
        .prepared_frame_batch_id()
        .expect("skipped native frame lost its prepared batch");
    server.complete_no_visual_change_frame_batch(batch_id);
    retire_logical_scene_generation(last_logical_scene_generation, scene_generation, true);
    *queued_redraw_requested = false;
    *last_client_cursor_damage = current_client_cursor_damage;
    *last_software_cursor_damage = current_software_cursor_damage;
    true
}

pub(crate) const fn primary_redraw_requested(
    redraw_requested: bool,
    queued_redraw_requested: bool,
    cursor_deadline_due: bool,
    client_cursor_software_work: bool,
) -> bool {
    redraw_requested
        || queued_redraw_requested
        || (cursor_deadline_due && client_cursor_software_work)
}

pub(crate) const fn primary_render_admission_blocked(
    render_worker_busy: bool,
    completion_pending: bool,
    admission_stopped: bool,
) -> bool {
    render_worker_busy || completion_pending || admission_stopped
}

pub(crate) const fn render_worker_received_visual_demand(
    coalesced_count_at_dispatch: u64,
    current_coalesced_count: u64,
) -> bool {
    current_coalesced_count > coalesced_count_at_dispatch
}

/// Reactor-owned evidence from the render decision that cannot be rebuilt
/// from live compositor state after an asynchronous worker completion.
pub(super) struct AtomicRenderOuterContinuation {
    pub(super) scene_generation: u64,
    pub(super) render_generation: u64,
    pub(super) output_epoch: OutputEpochId,
    pub(super) render_ahead: bool,
    pub(super) pacing_mode: NativeOutputPacingMode,
    pub(super) can_queue_worker_next: bool,
    pub(super) frame_target_at_admission: Option<PresentationTarget>,
    pub(super) frame_target_sequence: Option<u64>,
    pub(super) frame_target_presentation_ns: Option<u64>,
    pub(super) render_observed_at_ns: u64,
    pub(super) cursor_epoch: u64,
    pub(super) coalesced_demand_count_at_dispatch: u64,
    pub(super) output_width: u32,
    pub(super) output_height: u32,
    pub(super) o1_admission: Option<O1AdmissionObservation>,
    pub(super) presentation_snapshot: Option<oblivion_one::compositor::PresentationFrameSnapshot>,
    /// Canonical scene and window-exit evidence of the frame being rendered.
    /// Window close admission reads the promoted scene's evidence; dropping
    /// it here declined every close animation on the Atomic path.
    pub(super) canonical_scene_evidence:
        Option<oblivion_one::compositor::PresentedCanonicalSceneSnapshot>,
    pub(super) window_exit_evidence: Vec<oblivion_one::compositor::WindowExitFrameEvidence>,
    pub(super) cursor_damage: Option<(
        Option<NativeClientCursorDamageState>,
        Option<NativeDamageRect>,
    )>,
}

/// Hardware Auto cursor work is admitted as a PlaneDelta and must not seed a
/// primary scene render. Software fallback and legacy policy work keep their
/// existing visual repaint path.
pub(crate) const fn cursor_work_requires_primary_repaint(
    policy: super::frame::NativeCursorSchedulingPolicy,
    cursor_deadline_due: bool,
    cursor_output_work_pending: bool,
    software_overlay_pending: bool,
) -> bool {
    cursor_deadline_due
        && cursor_output_work_pending
        && (!matches!(policy, super::frame::NativeCursorSchedulingPolicy::Auto)
            || software_overlay_pending)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn admit_repaint_visual_work(
    frame_pacing: &mut NativeFramePacing,
    frame_scheduler: &mut NativeFrameScheduler,
    now_ns: u64,
    render_generation: u64,
    primary_redraw: bool,
    repaint: bool,
    queued_redraw_requested: &mut bool,
    cursor_deadline_due: bool,
    client_cursor_software_work: bool,
) -> NativeResult<()> {
    if !repaint {
        return Ok(());
    }

    let reason = if *queued_redraw_requested {
        NativeVisualWorkQueueReason::QueuedRedrawRetry
    } else if cursor_deadline_due && client_cursor_software_work {
        NativeVisualWorkQueueReason::CursorSoftwareFallback
    } else {
        NativeVisualWorkQueueReason::SceneRepaint
    };
    queue_visual_work(
        frame_pacing,
        frame_scheduler,
        now_ns,
        render_generation,
        reason,
    )?;
    *queued_redraw_requested |= primary_redraw;
    Ok(())
}

fn run_scaled_probe_candidate(
    probe_cache: &mut ScaledPrimaryProbeCache,
    scanout: &NativeScanoutBackend,
    worker: Option<&crate::native_output::kms_worker::KmsCommitWorkerHandle>,
    candidate: &oblivion_one::compositor::DirectScanoutProbeCandidate,
    output_id: OutputId,
    drm_session_generation: DrmSessionGeneration,
    output_epoch: OutputEpochId,
    pipeline: Option<&oblivion_one::native::kms::AtomicPipelineProperties>,
    mode_width: u32,
    mode_height: u32,
    content_type: DrmContentType,
    cursor_atomic_key: Option<CursorAtomicValidationKey>,
    worker_available: bool,
    safe_to_probe: bool,
) {
    probe_cache.observe_candidate();
    if let Some((completed_key, result)) = probe_cache.poll_pending_test() {
        match result {
            Ok(()) => {
                let result = ScaledPrimaryProbeResult::Supported;
                probe_cache.record_test_result(completed_key, result.clone());
                log_scaled_probe_result(&result, completed_key);
            }
            Err(error) if error.kind == oblivion_one::native::kms::AtomicKmsErrorKind::Busy => {
                probe_cache.record_busy_skip();
            }
            Err(error) => {
                let result = ScaledPrimaryProbeResult::Rejected(error.to_string());
                probe_cache.record_test_result(completed_key, result.clone());
                log_scaled_probe_result(&result, completed_key);
            }
        }
    }
    let Some(pipeline) = pipeline else {
        probe_cache.record_unavailable_skip();
        return;
    };
    let Some(key) = ScaledPrimaryProbeKey::new(
        output_id,
        drm_session_generation,
        output_epoch,
        pipeline,
        mode_width,
        mode_height,
        &candidate.buffer,
        content_type,
        cursor_atomic_key,
    ) else {
        probe_cache.record_busy_skip();
        return;
    };
    if probe_cache.lookup(key).is_some() {
        return;
    }
    if probe_cache.has_pending_test() {
        probe_cache.record_busy_skip();
        return;
    }
    if !worker_available {
        probe_cache.record_unavailable_skip();
        return;
    }
    if !safe_to_probe {
        probe_cache.record_busy_skip();
        return;
    }
    let geometry = match key.geometry() {
        Ok(geometry) => geometry,
        Err(error) => {
            let result = probe_cache.record_import_failure(key, error.to_string());
            log_scaled_probe_result(&result, key);
            return;
        }
    };
    match scanout.import_scaled_probe_framebuffer(candidate) {
        Ok(Some(framebuffer)) => {
            let Some(worker) = worker else {
                probe_cache.record_busy_skip();
                return;
            };
            match worker.queue_primary_geometry_test_if_idle(
                framebuffer.framebuffer,
                geometry,
                content_type,
            ) {
                None => probe_cache.record_busy_skip(),
                Some(response) => probe_cache.start_test(key, response),
            }
        }
        Ok(None) => {
            let result = probe_cache.record_import_failure(
                key,
                "active scanout backend cannot import diagnostic DMA-BUFs".to_string(),
            );
            log_scaled_probe_result(&result, key);
        }
        Err(error) => {
            let result = probe_cache.record_import_failure(key, error.to_string());
            log_scaled_probe_result(&result, key);
        }
    }
}

impl NativeRuntime {
    pub(super) fn render_present_and_update_metrics(
        &mut self,
        cycle: &mut NativeCycleState,
    ) -> NativeResult<()> {
        let effective_vrr_policy = self.effective_head_vrr_policy();
        let vrr_policy = &effective_vrr_policy;
        let perf = self.perf;
        let Self {
            server,
            head:
                OutputHead {
                    kms_backend,
                    modern_color,
                    output_id,
                    target,
                    mode_label,
                    output_refresh_rate,
                    output_epoch,
                    scanout,
                    cursor_output_arbitration,
                    cursor_render_mode,
                    atomic_cursor,
                    legacy_cursor,
                    output_render_fence_token,
                    kms_commit_worker,
                    kms_commit_worker_transport,
                    pending_render_worker_identity,
                    pending_render_worker_context,
                    pending_render_worker_outer,
                    pending_render_worker_completion,
                    render_worker_admission_stopped,
                    frame_scheduler,
                    atomic_commit_arbiter,
                    emergency_quarantined_worker_jobs,
                    output_transactions,
                    presented_planes,
                    confirmed_kms_presentation,
                    presentation_timing,
                    cursor_timing,
                    presentation_deadline,
                    scheduled_presentation_target,
                    render_latch_target,
                    vrr_cadence,
                    render_journal,
                    adaptive_buffering,
                    triple_buffer_policy,
                    pending_proven_deadline_miss: _,
                    last_rendered_scene_generation,
                    last_primary_presented_at_ns,
                    last_direct_candidate_key,
                    direct_fallback_tracker,
                    last_refresh_sequence,
                    last_submitted_cursor_epoch,
                    scene_history,
                    last_client_cursor_damage,
                    last_software_cursor_damage,
                    last_client_cursor_path,
                    render_demand_coalesced_count,
                    direct_render_retry_deadline_ns,
                    frame_index,
                    mismatched_pageflip_events: _,
                    stale_pageflip_events: _,
                    presentation_cadence: _,
                    frame_pacing,
                    last_acquire_ready_at_ns,
                    scaled_primary_probe,
                    ..
                },
            cursor_image,
            cursor_manager,
            perf: _,
            kms,
            drm_session_generation,
            drm_timestamp_clock: _,
            presentation_clock: _,
            frame_renderer,
            input_state,
            cursor_preference,
            cursor_scheduling_policy,
            direct_scanout_preference,
            input_devices: _,
            acquire_notifier: _,
            acquire_watches,
            parked_acquire_watches: _,
            event_loop,
            dmabuf_gpu_release_registry,
            drm_reactor_token: _,
            effective_app_gpu_policy: _,
            queued_redraw_requested,
            known_toplevels: _,
            pending_launches: _,
            presentation_trace,
            cursor_responsiveness,
            cursor_reveal_trace,
            slow_cycle_trace,
            resize_perf: _,
            pointer_constraint_backend: _,
            render_telemetry,
            seat_session: _,
            process_supervisor: _,
            shutdown: _,
            session,
            #[cfg(test)]
            native_io_recorder,
            ..
        } = self;
        #[rustfmt::skip]
        let validation_base_context = (
            kms_commit_worker.as_ref(),
            *presented_planes,
            output_epoch.get(),
            target.crtc_id,
            output_transactions.output_id(),
        );
        let wakeup = &cycle.wakeup;
        let worker_mode = *kms_commit_worker_transport == KmsCommitWorkerTransport::Worker;
        let mut frame_completed = cycle.frame_completed;
        let mut frame_rendered = cycle.frame_rendered;
        let mut frame_submitted = cycle.frame_submitted;
        #[rustfmt::skip] let (pageflip_drain_us, pageflip_completed, pageflip_pending_at_tick) = (cycle.pageflip_drain_us, cycle.pageflip_completed, cycle.pageflip_pending_at_tick);
        let tick_us = cycle.tick_us;
        #[rustfmt::skip] let (accepted, redraw_requested, skipped_input_repaints, input_drain_us, raw_input_events, coalesced_input_events) = (cycle.accepted, cycle.redraw_requested, cycle.skipped_input_repaints, cycle.input_drain_us, cycle.raw_input_events, cycle.coalesced_input_events);
        #[rustfmt::skip] let (render_generation, _scene_generation, scene_changed, pending_frame_work) = refreshed_published_state(server, *last_rendered_scene_generation);
        let effect_demand = server.effect_frame_demand_snapshot();
        let pacing_now_ns = monotonic_now_ns()?;
        vrr_cadence.begin_overlap_cycle(pacing_now_ns);
        let slow_cycle_enabled = slow_cycle_trace.enabled();
        let cursor_planning_started_at_ns =
            slow_cycle_enabled.then(monotonic_now_ns).transpose()?;
        let max_cursor_extent =
            hardware_cursor_extent(atomic_cursor.as_ref(), legacy_cursor.is_some());
        #[rustfmt::skip] synchronize_active_cursor_image(server, cursor_manager, cursor_image, frame_renderer, scanout, queued_redraw_requested, max_cursor_extent);
        let (client_cursor, client_surface_content_active, cursor_visible) =
            resolve_native_cursor_visibility(server, input_state);
        #[rustfmt::skip] prepare_legacy_cursor_for_frame(legacy_cursor, kms, target.crtc_id, cursor_image, cursor_render_mode, cursor_manager, server.client_cursor_surface_active(), perf)?;
        let (mut runtime_plane_plan, mut client_cursor_hardware_usable) = (None, false);
        if let Some(cursor) = atomic_cursor.as_mut() {
            let cursor_image_ready = prepare_cursor_image(
                cursor,
                cursor_image,
                cursor_manager.generation(),
                client_cursor,
                kms,
                input_state,
                cursor_manager,
                perf,
                server,
                scanout,
                worker_mode && kms_commit_worker.is_some() && modern_color.is_none()
                    && *cursor_preference != NativeCursorPreference::Software
                    && *cursor_scheduling_policy != NativeCursorSchedulingPolicy::Software
                    && cursor_visible && confirmed_kms_presentation.mode == OutputPresentationMode::Vsync
                    && super::presentation_cursor::cursor_dmabuf_enabled(),
            );
            trace_cursor_desired_state(server, cursor);
            let plan = apply_cursor_policy_with_runtime_inputs(
                CursorPolicyContext {
                    cursor,
                    cursor_visible,
                    cursor_image_ready,
                    output_width: target.width,
                    output_height: target.height,
                    cursor_preference: *cursor_preference,
                    cursor_scheduling_policy: *cursor_scheduling_policy,
                    presented_primary: presented_planes.primary,
                    predictive_triple_active: adaptive_buffering.desired_credit() > 1,
                    client_surface_content_active,
                    cursor_render_mode,
                    last_client_cursor_damage,
                },
                kms_commit_worker.as_ref(),
                output_epoch.get(),
                target.crtc_id,
                *scheduled_presentation_target,
                presented_planes.cursor,
                atomic_commit_arbiter.atomic_commit_pending(),
                perf,
            );
            trace_cursor_plane_plan(
                server,
                cursor,
                &plan,
                presented_planes.cursor,
                atomic_commit_arbiter.atomic_commit_pending(),
            );
            client_cursor_hardware_usable = plan_uses_hardware_cursor(&plan);
            runtime_plane_plan = Some(plan);
        } else if client_surface_content_active {
            *cursor_render_mode = NativeCursorRenderMode::SoftwareClient;
        } else if *cursor_preference == NativeCursorPreference::Software || legacy_cursor.is_none()
        {
            *cursor_render_mode = NativeCursorRenderMode::Software;
        } else {
            *cursor_render_mode = NativeCursorRenderMode::Hardware;
        }
        if let Some(cursor) = atomic_cursor.as_mut() {
            cursor.set_hardware_path_active(
                *cursor_render_mode == NativeCursorRenderMode::Hardware
                    && !cursor.capability_quarantined(),
            );
        }
        let (current_client_cursor_damage, current_software_cursor_damage) = cursor_damage_states(
            client_cursor,
            target.width,
            target.height,
            *cursor_render_mode,
            cursor_visible,
            client_surface_content_active,
            input_state,
            cursor_image,
        );
        let client_cursor_software_work = planned_client_cursor_software_work(
            runtime_plane_plan.as_ref(),
            client_cursor_hardware_usable,
            last_client_cursor_damage.as_ref(),
            current_client_cursor_damage,
            client_surface_content_active,
        );
        let mut effective_cursor = effective_cursor_for_plan(
            runtime_plane_plan.as_ref(),
            atomic_cursor.as_ref(),
            *cursor_render_mode,
            cursor_visible,
        );
        #[rustfmt::skip] let planned_cursor_delivery = presented_delivery_for_plan(runtime_plane_plan.as_ref(), &effective_cursor);
        let cursor_state_changed = atomic_cursor
            .as_ref()
            .is_some_and(|cursor| cursor.needs_submission_for(effective_cursor.as_ref()));
        let cursor_epoch = atomic_cursor.as_ref().map_or(
            *last_submitted_cursor_epoch,
            NativeAtomicCursor::desired_epoch,
        );
        let primary_cursor = plan_primary_cursor_presentation(runtime_plane_plan.as_ref());
        let hardware_cursor_work_pending = planned_hardware_cursor_work_pending(
            runtime_plane_plan.as_ref(),
            cursor_state_changed,
            atomic_cursor.as_ref(),
            *cursor_render_mode,
        );
        let scheduler_now = MonotonicTimestampNs::new(monotonic_now_ns()?);
        let refresh_interval = Duration::from_nanos(output_refresh_rate.interval_ns());
        let prediction = render_journal.prediction_at_with_kms_guard(
            scheduler_now,
            refresh_interval,
            presentation_timing.apply_guard_ns(),
        );
        frame_pacing.note_prediction(prediction);
        // A client-led resize plans against the recent p95, not the window
        // max: one slow render before the drag (the window mapping) otherwise
        // stays the max for 120 samples, and its cost either kept the latch
        // off or planned two refreshes ahead, so the first ~0.5 s of every
        // drag showed content 2-3 refreshes late (measured 2026-11-15). A
        // real overload still shows in the p95, and a miss resets the
        // estimator to its independent floor.
        let client_led_resize = server.client_led_resize_active();
        let predicted_total_cost = Duration::from_nanos(if client_led_resize {
            prediction
                .sustained_total_cost_ns
                .min(prediction.total_cost_ns)
        } else {
            prediction.total_cost_ns
        });
        let explicit_output = matches!(&**scanout, NativeScanoutBackend::AtomicEglGbm(_));
        let pending_target = if explicit_output {
            pending_fixed_target_for_scanout(scanout)?
        } else {
            None
        };
        let primary_ordering_target =
            cursor_primary_ordering_target(*scheduled_presentation_target, pending_target);
        let cursor_dispatch_budget_ns = kms_commit_worker.as_ref().map_or(
            crate::native_output::kms_worker::DISPATCH_GUARD_NS,
            |worker| {
                worker.dispatch_budget_ns(
                    crate::native_output::kms_worker::KmsServiceClass::CursorPlaneDelta,
                    output_epoch.get(),
                )
            },
        );
        let cursor_target_opportunity = plan_runtime_cursor_service_opportunity(
            presentation_deadline,
            cursor_timing,
            scheduler_now,
            primary_ordering_target,
            cursor_dispatch_budget_ns,
            cursor_output_arbitration.service_opportunity(),
            *kms_commit_worker_transport,
            confirmed_kms_presentation.vrr_request_confirmed_for(output_epoch.get()),
        );
        let cursor_service_opportunity = (*cursor_scheduling_policy
            == super::frame::NativeCursorSchedulingPolicy::Auto)
            .then_some(cursor_target_opportunity)
            .flatten();
        log_client_cursor_path_if_changed(
            *output_id,
            last_client_cursor_path,
            client_surface_content_active,
            client_cursor_hardware_usable,
            presented_planes
                .primary
                .is_some_and(|assignment| assignment.is_direct()),
            client_cursor,
            perf,
        );
        let _ = client_cursor;
        let (cursor_output_work_changed, _, _) = update_cursor_output_arbitration(
            cursor_output_arbitration,
            *cursor_scheduling_policy,
            cursor_epoch,
            *last_submitted_cursor_epoch,
            pacing_now_ns,
            frame_scheduler,
            client_cursor_software_work,
            hardware_cursor_work_pending,
            cursor_service_opportunity,
        );
        let workspace_animation_work =
            server.tick_workspace_overview() | server.workspace_presentation_active();
        let (fullscreen_metrics, scene_vrr_policy, owner_root, owner) = server.vrr_scheduler_observation(*vrr_policy);
        let refresh_control = kms_backend.refresh_control_capabilities();
        let generation_rejected = matches!(&**scanout, NativeScanoutBackend::AtomicEglGbm(explicit)
            if explicit.vrr_generation_rejected(output_epoch.get()));
        let refresh_availability = vrr_cadence.update_refresh_control(
            output_epoch.get(),refresh_control,generation_rejected,scheduler_now.get());
        let vrr_policy = &scene_vrr_policy;
        if refresh_availability.available() {
            vrr_cadence.update_cadence_owner_context(scene_vrr_policy,owner_root,
                server.vrr_owner_generation(output_transactions.output_id()),scheduler_now.get());
        }
        vrr_cadence.set_desktop_context(refresh_availability.available() && scene_vrr_policy == VrrPolicy::On && owner_root.is_none(), scheduler_now.get());
        if let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut **scanout {
            explicit.set_vrr_cadence_unstable(vrr_cadence.presentation_cadence_unstable());
        }
        vrr_cadence.secondary_hold_mut().observe_scene_owner(
            scheduler_now.get(),
            server.scene_render_generation(),
            owner,
        );
        if vrr_overlap_enabled()
            && let Some((root, sequence)) = owner
            && vrr_cadence.secondary_hold().needs_overlap_receipt(sequence)
        {
            let receipt = server.fullscreen_owner_commit_receipt_ns(root, sequence);
            vrr_cadence
                .secondary_hold_mut()
                .observe_overlap_receipt(sequence, receipt);
        }
        let adaptive_sync_candidate = refresh_availability.available()
            && vrr_policy
                .cadence_blocker(
                    owner.is_some(),
                    vrr_cadence.presentation_cadence_unstable(),
                )
                .is_none();
        let cursor_hardware_usable = if client_surface_content_active {
            client_cursor_hardware_usable
        } else {
            planned_cursor_hardware_usable(
                runtime_plane_plan.as_ref(),
                atomic_cursor.as_ref(),
                *cursor_render_mode,
                cursor_visible,
            )
        };
        let vrr_cursor_eligible = cursor_state_changed
            && *cursor_scheduling_policy == super::frame::NativeCursorSchedulingPolicy::Auto
            && confirmed_kms_presentation.vrr_request_confirmed_for(output_epoch.get())
            && adaptive_sync_candidate
            && owner.is_some()
            && !server.has_pending_interactive_visual_work()
            && cursor_hardware_usable
            && !client_cursor_software_work
            && vrr_cursor_piggyback_enabled()
            && atomic_cursor
                .as_ref()
                .zip(effective_cursor.as_ref())
                .is_some_and(|(cursor, desired)| cursor_position_only(cursor.current(), desired));
        let expected_owner_ns = if vrr_cursor_eligible {
            vrr_cadence
                .secondary_hold()
                .next_stable_owner_commit_ns(scheduler_now.get())
        } else {
            None
        };
        cursor_output_arbitration.update_vrr_piggyback_hold(
            scheduler_now.get(),
            vrr_cursor_eligible,
            expected_owner_ns,
            scene_changed || pending_frame_work || redraw_requested || *queued_redraw_requested,
        );
        let cursor_deadline_due = cursor_output_arbitration.due(scheduler_now.get());
        let cursor_work_pending = cursor_work_requires_primary_repaint(
            *cursor_scheduling_policy,
            cursor_deadline_due,
            cursor_output_work_changed,
            client_cursor_software_work,
        );
        let direct_recovery_pending =
            direct_fallback_tracker.is_some() || scanout.direct_must_yield();
        let primary_redraw_requested = primary_redraw_requested(
            redraw_requested,
            *queued_redraw_requested || direct_recovery_pending,
            cursor_deadline_due,
            client_cursor_software_work,
        );
        let repaint_decision = native_repaint_decision(NativeRepaintInputs {
            accepted_clients: accepted > 0,
            render_generation_changed: scene_changed,
            pending_frame_work,
            only_pending_surface_frame_callbacks: server.has_only_pending_surface_frame_callbacks(),
            redraw_requested: primary_redraw_requested,
            cursor_work_pending,
            effect_work_pending: effect_demand.continuous_visible,
            effect_dirty_region: effect_demand.dirty_region.clone(),
            page_flip_pending: false,
            workspace_animation_work,
        });
        if let Some(start_ns) = cursor_planning_started_at_ns {
            slow_cycle_trace.record_phase(
                SlowCyclePhase::PresentationCursorPlanning,
                start_ns,
                monotonic_now_ns()?,
            );
        }
        let floor_transition_unstable = vrr_cadence.floor_transition_unstable(scheduler_now.get());
        let secondary_hold = vrr_cadence.secondary_hold_mut();
        let vrr_overlap_owner_interval = if vrr_overlap_enabled() && !floor_transition_unstable {
            secondary_hold.fresh_new_owner_interval(scheduler_now.get())
        } else {
            None
        };
        // A solitary owner has no secondary work beside it to hold (its own
        // follow-up commits and direct scanout bump the scene too). A redraw
        // queued by a render that received demand while in flight is held
        // like any other: live, that demand was the overlay's next frame.
        let secondary_hold_eligible = super::secondary_hold::secondary_hold_enabled()
            // Capture demand is not an ordinary secondary animation. Its
            // next composited carrier must not wait for the game's cadence.
            && !scanout.has_staged_gpu_screencopy()
            && !direct_recovery_pending
            && adaptive_sync_candidate
            && !floor_transition_unstable
            && !server.lock_scenery_active()
            && !fullscreen_metrics.solitary_tree_active
            && (fullscreen_metrics.cadence_owner_active || secondary_hold.stable_cadence())
            && confirmed_kms_presentation.vrr_request_confirmed_for(output_epoch.get())
            && !cursor_work_pending
            && !server.has_pending_interactive_visual_work()
            && !matches!(*vrr_policy, VrrPolicy::Off)
            && !effect_demand.continuous_visible
            && !server.workspace_presentation_active()
            && !frame_scheduler.visual_work_queued();
        let was_held = secondary_hold.held();
        let held_until_ns = repaint_decision
            .repaint
            .then(|| {
                secondary_hold.hold_until_ns(
                    pacing_now_ns,
                    secondary_hold_eligible,
                    render_generation,
                )
            })
            .flatten();
        if let Some(held_until_ns) = held_until_ns {
            if !was_held {
                let owner_interval_ns = secondary_hold.owner_interval_ns();
                let since_owner_ns = secondary_hold
                    .last_owner_change_ns()
                    .map_or(0, |owner_ns| pacing_now_ns.saturating_sub(owner_ns));
                let render_worker_busy = scanout.render_worker_busy();
                perf.log("native.vrr_secondary_hold", || {
                    vec![
                        NativePerfField::str("action", "hold"),
                        NativePerfField::u64("at_ns", pacing_now_ns),
                        NativePerfField::u64("hold_ns", held_until_ns - pacing_now_ns),
                        NativePerfField::u64("since_owner_ns", since_owner_ns),
                        NativePerfField::u64("owner_interval_ns", owner_interval_ns),
                        NativePerfField::bool("scene_changed", scene_changed),
                        NativePerfField::bool("redraw_requested", primary_redraw_requested),
                        NativePerfField::bool("pending_frame_work", pending_frame_work),
                        NativePerfField::bool("render_worker_busy", render_worker_busy),
                    ]
                });
            }
        } else if repaint_decision.repaint {
            let held_since_ns = secondary_hold.held_since_ns();
            if let Some(release) = secondary_hold.note_admitted(render_generation) {
                perf.log("native.vrr_secondary_hold", || {
                    vec![
                        NativePerfField::str("action", release.as_str()),
                        NativePerfField::u64("at_ns", pacing_now_ns),
                        NativePerfField::u64(
                            "held_ns",
                            held_since_ns.map_or(0, |since| pacing_now_ns.saturating_sub(since)),
                        ),
                    ]
                });
            }
            admit_repaint_visual_work(
                frame_pacing,
                frame_scheduler,
                pacing_now_ns,
                render_generation,
                primary_redraw_requested,
                true,
                queued_redraw_requested,
                cursor_deadline_due,
                client_cursor_software_work,
            )?;
        } else if repaint_decision.protocol_only_present {
            frame_scheduler.queue_protocol_work(monotonic_now_ns()?);
        }
        let vrr_policy = *vrr_policy;
        let compatibility_vrr_policy = if adaptive_sync_candidate { vrr_policy } else { VrrPolicy::Off };
        let tearing_policy = oblivion_one::compositor::TearingPolicy::configured();
        log_fullscreen_plan_change(server);
        let solitary_fullscreen = fullscreen_metrics.solitary_tree_active;
        // Only consult the tree's async hint when policy and scene permit
        // tearing. This avoids an otherwise unused surface traversal.
        let async_candidate = tearing_policy.allows_async_request()
            && solitary_fullscreen
            && server
                .fullscreen_tree_presentation_metadata()
                .is_some_and(|metadata| metadata.hint.is_async());
        // Keep reactive pacing until the adaptive primary has transitioned out.
        let adaptive_sync_in_flight = confirmed_kms_presentation
            .vrr_request_confirmed_for(output_epoch.get())
            || atomic_commit_arbiter.adaptive_primary_pending(output_epoch.get(), |id| {
                output_transactions.transaction(id).is_some_and(|record| {
                    let state = record.descriptor().presentation_state_key();
                    state.output_generation == output_epoch.get() && state.mode.uses_vrr()
                })
            });
        let reactive_presentation_candidate = phase1_reactive_pacing_candidate(
            adaptive_sync_candidate || adaptive_sync_in_flight,
            async_candidate,
        );
        let triple_capability = match scanout.explicit_output_swapchain() {
            Some(swapchain) => derive_triple_capability(TripleCapabilityInputs {
                atomic_kms: kms_backend.effective_kind() == KmsBackendKind::Atomic,
                explicit_swapchain: true,
                slot_capacity: swapchain.slot_capacity(),
                primary_in_fence: kms_backend
                    .atomic()
                    .is_some_and(|atomic| atomic.discovery().optional.in_fence_fd),
                render_fence_export: true,
                submission_transport_healthy: match kms_commit_worker_transport {
                    KmsCommitWorkerTransport::Synchronous => true,
                    KmsCommitWorkerTransport::Worker => kms_commit_worker
                        .as_ref()
                        .is_some_and(|worker| worker.fatal_reason().is_none()),
                },
                session_active: session.permits_output(),
                pool_generation_stable: scanout
                    .explicit_output_pool_generation()
                    .is_some_and(|pool_generation| pool_generation == swapchain.pool_generation()),
                ordinary_vsync: !reactive_presentation_candidate,
                swapchain_poisoned: swapchain.is_poisoned(),
                software_cursor_visible: cursor_visible && cursor_render_mode.is_software(),
            }),
            None if kms_backend.effective_kind() != KmsBackendKind::Atomic => {
                TripleCapability::Unavailable(TripleCapabilityBlocker::NonAtomicKms)
            }
            None => {
                TripleCapability::Unavailable(TripleCapabilityBlocker::ExplicitSwapchainUnavailable)
            }
        };
        let credit_before = adaptive_buffering.desired_credit();
        adaptive_buffering.apply_capability(triple_capability);
        // Do not carry old pressure into a cold restart. No owned frame or
        // scheduled reservation is discarded, and no idle wake-up is armed.
        if pending_target.is_none()
            && scheduled_presentation_target.is_none()
            && !atomic_commit_arbiter.atomic_commit_pending()
            && !scanout.page_flip_pending()
            && !scanout.ready_frame_queued()
            && !scanout.output_render_in_progress()
            && let Some(last_presented) = *last_primary_presented_at_ns
        {
            adaptive_buffering.expire_idle_credit(
                scheduler_now.get().saturating_sub(last_presented),
                refresh_interval,
            );
        }
        // Credit 2 follows sustained overload; one slow render must not pin it
        // for the whole risk window. Planning below keeps the full estimate.
        let estimate = pipeline_service_estimate_for_prediction(&prediction)
            .with_selected_end_to_end_service_ns(
                adaptive_buffering.overlap_grant_cost_ns(&prediction),
            );
        let (overlap_required_ns, slack_ns) =
            overlap_and_slack_for_current_opportunity(pending_target, refresh_interval, estimate);
        let o1_demand = observe_current_o1_opportunity(
            adaptive_buffering,
            pending_target,
            overlap_required_ns,
            slack_ns,
            refresh_interval,
        );
        let requested_credit = phase1_desired_primary_credit(
            reactive_presentation_candidate,
            o1_demand.desired_credit_after,
        );
        // The same congestion evidence used by speculative KMS admission
        // can suppress new overlap, without revoking O1 demand or ownership.
        let queue_pressure = if worker_mode { kms_commit_worker.as_ref()
            .map_or(0, |worker| worker.queue_pressure_phase(output_epoch.get())) } else { 0 };
        let queue_congested = queue_pressure >= 2;
        let desired_credit = super::presentation_o1::queue_pressure_credit(
            requested_credit, *triple_buffer_policy, queue_congested);
        if requested_credit > desired_credit && let Some(worker) = kms_commit_worker.as_ref() {
            worker.record_queue_pressure_limited_cycle();
        }
        // One frame at a time while the output drains before the panel is
        // turned off; a successor would keep the queue from emptying.
        let desired_credit = if scanout.composited_only() { 1 } else { desired_credit };
        let render_ahead_allowed = desired_credit > 1;
        // Capacity is not a demand to consume it. Keep already-owned ready
        // frames eligible for handoff while only arming new render-ahead
        // work when its current sustained pressure warrants overlap.
        let forced_triple = *triple_buffer_policy == AdaptiveTripleBufferPolicy::Force;
        let overlap_cost = Duration::from_nanos(estimate.end_to_end_service_ns());
        let render_ahead_cost = if forced_triple
            || scheduled_presentation_target
                .is_some_and(|target| target.reason == PresentationTargetReason::CommitTiming)
        {
            predicted_total_cost
        } else {
            overlap_cost
        };
        let can_arm_render_ahead = new_render_ahead_required(
            desired_credit,
            forced_triple,
            overlap_required_ns,
        ) && pending_target.is_some()
            && scanout.render_target_available_for_limit(desired_credit)
            && !scanout.render_worker_busy()
            && pending_render_worker_completion.is_none()
            && !*render_worker_admission_stopped
            && !matches!(
                presented_planes.primary,
                Some(
                    crate::native_output::presentation::pipeline::PresentedPrimaryState::Direct { .. }
                )
            )
            && super::presentation_direct::direct_primary_in_flight_phase(atomic_commit_arbiter)
                .is_none();
        *scheduled_presentation_target =
            prepare_presentation_target(*scheduled_presentation_target);
        #[rustfmt::skip] let (render_generation, _scene_generation, scene_changed, pending_frame_work) = refreshed_published_state(server, *last_rendered_scene_generation);
        let pending_interactive_visual_work = server.has_pending_interactive_visual_work();
        let previously_scheduled = *scheduled_presentation_target;
        let abandoned_before = presentation_deadline.pre_render_abandoned();
        *scheduled_presentation_target = plan_visual_target_for_budget(
            presentation_deadline,
            can_arm_render_ahead,
            pending_target,
            scheduler_now,
            render_ahead_cost,
            explicit_output,
            frame_scheduler.visual_work_queued(),
            forced_triple,
            *scheduled_presentation_target,
        );
        if presentation_trace.enabled()
            && presentation_deadline.pre_render_abandoned() != abandoned_before
            && let Some(target) = previously_scheduled
        {
            presentation_trace.record_target_rejected(
                *output_id,
                scheduler_now.get(),
                target,
                PresentationTargetRejection::SupersededByPendingFrame,
            );
        }
        // A client-led resize commit lands by the last start that makes the
        // refresh; the lead timer aims its configures there.
        let render_latch_margin_ns =
            presentation_timing.render_latch_margin_ns(scheduler_now.get());
        server.note_resize_composite_lead(
            u64::try_from(predicted_total_cost.as_nanos())
                .unwrap_or(u64::MAX)
                .saturating_add(render_latch_margin_ns),
        );
        // Fixed refresh, nothing in flight: start the render late enough
        // that it still makes the refresh it would get now. A client-led
        // resize is always latched: its next commit is always on the way,
        // the lead timer lands it just before the latched start, and a later
        // start still presents at the same refresh (measured 2026-11-14:
        // cfg->present p50 10.5 -> 4.2 ms on the GL probe, 0 late frames).
        *render_latch_target = (explicit_output
            && (render_start_late_latch() || client_led_resize)
            && !reactive_presentation_candidate
            && !confirmed_kms_presentation.vrr_request_confirmed_for(output_epoch.get())
            && scheduled_presentation_target.is_none()
            && pending_target.is_none()
            && frame_scheduler.visual_work_queued())
        .then(|| {
            update_late_latched_render_target(
                presentation_deadline,
                *render_latch_target,
                scheduler_now,
                predicted_total_cost,
                prediction.p90_recent_render_ns,
                presentation_timing.apply_guard_ns(),
                render_latch_margin_ns,
            )
        })
        .flatten();
        let pacing_mode = if reactive_presentation_candidate {
            NativeOutputPacingMode::ReactiveDouble
        } else {
            pacing_mode_for_target(*scheduled_presentation_target)
        };
        let worker_queue_available = worker_mode
            && atomic_commit_arbiter.worker_slot_available()
            && kms_commit_worker
                .as_ref()
                .is_some_and(|worker| worker.admission_available());
        // VRR overlap is preparation capacity, not extra KMS credit.
        // A worker may prepare a successor only with an idle render lane;
        // the exact predecessor must still bind it before KMS admission.
        let vrr_overlap_intent = (|| {
            use oblivion_one::native::vrr_window::{
                VrrOverlapAdmission, VrrOverlapCostInput, VrrOverlapIntent, VrrOverlapPredecessor,
                qualify_overlap_cost, plan_adaptive_overlap_cost, adaptive_render_overlap_enabled,
            };
            let owner_interval = vrr_overlap_owner_interval?;
            let owner_root = owner?.0;
            let adaptive_overlap = adaptive_render_overlap_enabled();
            if adaptive_overlap && !vrr_cadence.overlap_feedback().permits(scheduler_now.get()) { return None; }
            if (queue_pressure != 0 && *triple_buffer_policy == AdaptiveTripleBufferPolicy::Auto)
                || desired_credit != 1
                || !adaptive_sync_candidate
                || async_candidate
                || confirmed_kms_presentation.mode != OutputPresentationMode::AdaptiveSync
                || !confirmed_kms_presentation.vrr_request_confirmed_for(output_epoch.get())
                || !worker_mode
                || !worker_queue_available
                || scanout.render_worker_busy()
                || pending_render_worker_identity.is_some()
                || pending_render_worker_context.is_some()
                || pending_render_worker_outer.is_some()
                || pending_render_worker_completion.is_some()
                || *render_worker_admission_stopped
                || !session.permits_output()
                || *triple_buffer_policy == AdaptiveTripleBufferPolicy::Off
                || cursor_state_changed
                || cursor_work_pending
                || client_cursor_software_work
                || (cursor_visible && cursor_render_mode.is_software())
                || pending_interactive_visual_work
                || workspace_animation_work
                || effect_demand.continuous_visible
                || server.workspace_presentation_active()
                || server.has_active_commit_timing_ownership()
                || pending_target.is_some()
                || scheduled_presentation_target.is_some()
                || !frame_scheduler.visual_work_queued()
                || atomic_commit_arbiter.worker_queued_kind().is_some()
                || !kms_backend
                    .atomic()
                    .is_some_and(|atomic| atomic.discovery().optional.in_fence_fd)
            {
                return None;
            }
            let swapchain = scanout.explicit_output_swapchain()?;
            if swapchain.slot_capacity() != 3
                || swapchain.is_poisoned()
                || swapchain.pool_generation() != output_epoch.get()
                || !swapchain.render_target_available_for_limit(2)
            {
                return None;
            }
            let pending = swapchain.pending_identity()?;
            if !matches!(atomic_commit_arbiter.kernel_submitted_kind(), Some(AtomicCommitKind::CompositedPrimary { transaction_id, .. }) if transaction_id == pending.frame.transaction_id)
            {
                return None;
            }
            let record = output_transactions.transaction(pending.frame.transaction_id)?;
            if !matches!(record.state(), OutputTransactionState::Submitted { token, .. } if token == pending.token)
                || record.descriptor().presentation_mode() != OutputPresentationMode::AdaptiveSync
                || record.descriptor().reservation() != pending.frame.reservation
            {
                return None;
            }
            let variable = pending.frame.reservation.variable()?;
            // The predecessor's VRR window is phase-free. Its exact physical
            // anchor plus recent near-ceiling evidence is used only to limit
            // speculative preparation, never as a deadline or KMS permit.
            let oblivion_one::native::presentation_timing::PresentationTiming::VrrWindow {
                anchor,
                preferred_present,
                ..
            } = variable.timing()
            else {
                return None;
            };
            let claim = swapchain.last_presented_primary_claim()?;
            if claim.presentation_time != anchor
                || claim.clock_generation != variable.opportunity().id().clock_generation()
                || claim.sequence.checked_add(1) != Some(variable.opportunity().id().sequence())
            {
                return None;
            }
            let shortest_ns = output_refresh_rate.interval_ns();
            let upper_interval = vrr_cadence.overlap_upper_interval_ns(anchor.get(), shortest_ns);
            let admission_now = MonotonicTimestampNs::new(monotonic_now_ns().ok()?);
            // Recheck owner receipt freshness at the actual admission instant.
            if vrr_cadence.secondary_hold().fresh_new_owner_interval(admission_now.get()) != Some(owner_interval) {
                return None;
            }
            let cost = upper_interval.ok_or("unstable_physical_cadence").and_then(|upper| {
                let input = VrrOverlapCostInput {
                    now_ns: admission_now.get(), anchor_ns: anchor.get(),
                    shortest_interval_ns: shortest_ns, observed_upper_interval_ns: upper,
                    preferred_present_ns: preferred_present.get(),
                    render_p90_ns: prediction.p90_recent_render_ns,
                };
                let result = if adaptive_overlap {
                    plan_adaptive_overlap_cost(input,&prediction,render_journal.render_sample_count(),vrr_cadence.overlap_feedback().margin_ns())
                        .and_then(|window| {
                            if window.starts_at_ns > admission_now.get()
                                && vrr_cadence.secondary_hold().fresh_new_owner_interval(window.starts_at_ns) == Some(owner_interval)
                            {
                                vrr_cadence.arm_overlap_wake(pending.frame.transaction_id.get(),window.starts_at_ns,admission_now.get());
                            }
                            window.admit(admission_now.get())
                        })
                        .map(|decision| {
                            perf.log("native.vrr_render_ahead", || vec![
                                NativePerfField::str("action","adaptive_cost"),
                                NativePerfField::u64("preparation_ns",decision.preparation_ns),
                                NativePerfField::u64("margin_ns",decision.margin_ns),
                                NativePerfField::u64("pressure_cap_ns",decision.pressure_cap_ns),
                                NativePerfField::u64("sustained_service_ns",prediction.sustained_total_cost_ns),
                            ]);
                            decision.cost
                        })
                } else { qualify_overlap_cost(input) };
                result.map_err(|reason| match reason {
                    oblivion_one::native::vrr_window::VrrOverlapCostRejection::InvalidEvidence => "invalid_timing_evidence",
                    oblivion_one::native::vrr_window::VrrOverlapCostRejection::PreparationTooCheap => "preparation_too_cheap",
                    oblivion_one::native::vrr_window::VrrOverlapCostRejection::PredecessorAlreadyEligible => "predecessor_already_eligible",
                    oblivion_one::native::vrr_window::VrrOverlapCostRejection::TooEarly => "too_early",
                })
            });
            match cost {
                Ok(decision) => perf.log("native.vrr_render_ahead", || {
                    vec![
                        NativePerfField::str("action", "cost_qualified"),
                        NativePerfField::u64(
                            "predecessor_transaction_id",
                            pending.frame.transaction_id.get(),
                        ),
                        NativePerfField::u64("remaining_ns", decision.remaining_ns),
                        NativePerfField::u64("max_lead_ns", decision.max_lead_ns),
                        NativePerfField::u64("render_p90_ns", prediction.p90_recent_render_ns),
                    ]
                }),
                Err(reason) => {
                    perf.log("native.vrr_render_ahead", || {
                        vec![
                            NativePerfField::str("action", "cost_rejected"),
                            NativePerfField::str("reason", reason),
                            NativePerfField::u64(
                                "predecessor_transaction_id",
                                pending.frame.transaction_id.get(),
                            ),
                            NativePerfField::u64("render_p90_ns", prediction.p90_recent_render_ns),
                        ]
                    });
                    return None;
                }
            }
            let predecessor = VrrOverlapPredecessor {
                output: pending.frame.output_id,
                output_generation: output_epoch.get(),
                transaction: std::num::NonZeroU64::new(pending.frame.transaction_id.get())?,
                token: pending.token,
                opportunity: variable.opportunity().id(),
            };
            let intent = VrrOverlapIntent::prepare(
                predecessor,
                admission_now,
                refresh_interval,
                vrr_cadence.longest_interval(),
                VrrOverlapAdmission {
                    confirmed_adaptive_sync: true,
                    predecessor_is_variable_composited: true,
                    worker_transport_healthy: kms_commit_worker
                        .as_ref()
                        .is_some_and(|worker| worker.fatal_reason().is_none()),
                    triple_slots_available: true,
                    new_owner_content: true,
                    no_prepared_primary: true,
                    no_queued_commit: true,
                    no_interactive_or_timed_work: true,
                    stable_owner_interval: Some(owner_interval),
                },
            )
            .ok()?;
            if adaptive_overlap { Some(intent.with_owner_context(owner_root)?.with_owner_generation(server.vrr_owner_generation(output_transactions.output_id()))) } else { Some(intent) }
        })();
        if let Some(intent) = vrr_overlap_intent {
            perf.log("native.vrr_render_ahead", || {
                vec![
                    NativePerfField::str("action", "eligible_attempt"),
                    NativePerfField::u64(
                        "predecessor_transaction_id",
                        intent.predecessor().transaction.get(),
                    ),
                    NativePerfField::u64(
                        "owner_sequence",
                        owner.map_or(0, |(_, sequence)| sequence),
                    ),
                ]
            });
        }
        let preparation_credit = if vrr_overlap_intent.is_some() {
            2
        } else {
            desired_credit
        };
        let pipeline_snapshot = if explicit_output {
            let swapchain =
                super::presentation_pipeline::require_explicit_output_swapchain(scanout)?;
            let pipeline = build_output_pipeline_snapshot_with_presented(
                output_epoch.get(),
                target.crtc_id,
                pacing_mode,
                preparation_credit,
                swapchain,
                output_transactions,
                atomic_commit_arbiter,
                scanout.explicit_presented_direct_ownership(),
                *scheduled_presentation_target,
                triple_capability,
                *presented_planes,
            )
            .map_err(|error| {
                io::Error::other(format!(
                    "output pipeline snapshot mismatch: generation={} crtc={} kernel={:?} worker={:?} error={error}",
                    output_epoch.get(),
                    target.crtc_id,
                    atomic_commit_arbiter.pending_atomic_commit(),
                    swapchain.worker_queued_identity(),
                ))
            })?;
            log_output_pipeline_snapshot(
                perf,
                *triple_buffer_policy,
                pacing_mode,
                &pipeline,
                PipelineSchedulingDiagnostics::new(
                    *scheduled_presentation_target,
                    render_ahead_allowed,
                    worker_queue_available,
                ),
                adaptive_buffering.force_unavailable_blocker(),
                || output_transactions.validate_terminal_ownership().is_ok(),
            );
            Some(pipeline)
        } else {
            None
        };
        // The validated snapshot already contains the admission-filtered count.
        let effective_render_target_available = pipeline_snapshot.as_ref().map_or_else(
            || scanout.render_target_available(),
            |pipeline| pipeline.free_compositor_slots > 0,
        );
        // Keep demand transitions distinct from temporary pressure ceilings.
        if credit_before == 1 && requested_credit == 2 {
            frame_pacing.note_o1_credit2_grant();
        } else if credit_before == 2 && requested_credit == 1 {
            frame_pacing.note_o1_credit2_granted_not_consumed();
            if pipeline_snapshot
                .as_ref()
                .is_some_and(|pipeline| pipeline.future_primary_depth() > 0)
            {
                frame_pacing.note_o1_credit2_drain();
                frame_pacing.note_o1_credit2_refill_suppressed_while_draining();
            }
        }
        *direct_render_retry_deadline_ns = None;
        let mut scheduler_decision = if explicit_output {
            let decision = frame_scheduler.decision_with_pipeline_diagnostics(
                ExplicitAtomicSchedulerContext {
                    now: scheduler_now,
                    predicted_total_cost: Duration::from_nanos(prediction.total_cost_ns),
                    presentation_target: scheduled_presentation_target.or(*render_latch_target),
                    render_ahead_allowed,
                    vrr_overlap_allowed: vrr_overlap_intent.is_some(),
                    worker_queue_available,
                },
                pipeline_snapshot
                    .as_ref()
                    .expect("explicit output built a pipeline snapshot"),
            );
            if let Some(wait_reason) = decision.wait_reason {
                frame_pacing.note_pipeline_wait(wait_reason);
            }
            decision.action
        } else {
            frame_scheduler
                .decision_with_render_target(scheduler_now.get(), scanout.render_target_available())
        };
        if scheduler_decision == SchedulerDecision::PageFlipWatchdogExpired {
            perf.log("native.pageflip_watchdog", || {
                vec![
                    NativePerfField::u64("frame", *frame_index),
                    NativePerfField::u64("crtc", u64::from(target.crtc_id)),
                    NativePerfField::str("scanout", scanout.kind().metric_name()),
                    NativePerfField::str("kms_backend", kms_backend.effective_kind().as_str()),
                    NativePerfField::u64(
                        "pending_token",
                        scanout.pending_page_flip_token().unwrap_or(0),
                    ),
                    NativePerfField::u64("backend_generation", output_epoch.get()),
                    NativePerfField::u64("timeout_count", frame_scheduler.watchdog_timeout_count()),
                    NativePerfField::bool("drm_ready", wakeup.reasons.drm()),
                    NativePerfField::bool("final_drain_completed", pageflip_completed),
                ]
            });
            acquire_watches.shutdown(event_loop)?;
            return Err(io::Error::other(format!(
                "native page flip watchdog expired: backend={} crtc={} frame={} pending=true; final DRM drain found no completion",
                scanout.kind().metric_name(),
                target.crtc_id,
                frame_index
            ))
            .into());
        }
        if scheduler_decision == SchedulerDecision::ReadyTargetInvalidated {
            return Err(io::Error::other(
                "explicit Atomic ready frame belongs to an invalidated presentation target",
            )
            .into());
        }
        let cursor_plane_update_usable = cursor_hardware_usable
            || atomic_cursor.as_ref().is_some_and(|cursor| {
                cursor_state_changed && cursor.current().visible && !cursor_visible
            });
        let scaled_probe_enabled = scaled_primary_probe_enabled();
        let mut direct_inspection = inspect_direct_presentation(
            DirectPresentationInputs {
                server,
                output_id: *output_id,
                kms_kind: kms_backend.effective_kind(),
                atomic_cursor: atomic_cursor.as_ref(),
                cursor_render_mode: *cursor_render_mode,
                cursor_visible,
                client_surface_content_active,
                client_cursor_hardware_usable,
                legacy_cursor_available: legacy_cursor.is_some(),
                page_flip_pending: scanout.page_flip_pending(),
                atomic_commit_pending: atomic_commit_arbiter.atomic_commit_pending(),
                output_epoch: *output_epoch,
                effective_cursor: effective_cursor.as_ref(),
                last_direct_candidate_key,
                scene_changed,
                pending_frame_work,
                pending_interactive_visual_work,
                primary_redraw_requested,
                composited_capture_pending: scanout.has_staged_gpu_screencopy(),
                direct_active: presented_planes
                    .primary
                    .is_some_and(|assignment| assignment.is_direct())
                    && !pending_interactive_visual_work,
                direct_scanout_preference: *direct_scanout_preference,
                plane_decision: runtime_plane_plan.as_ref().map(|plan| &plan.decision),
            },
            scaled_probe_enabled,
        );
        server.reconcile_surface_scanout_candidate_with_retention(
            direct_inspection.candidate_surface_id,
            direct_inspection.feedback_retention_surface_id,
        );
        // Experimental P11 preparation is allocation-only and opportunistic.
        // In particular it must not add work on a ready render or busy KMS lane.
        if pending_direct_preparation_enabled() {
            // Eligibility and permission to start work are independent.
            // Temporary lane contention must not invalidate a live prediction.
            let root = (direct_scanout_preference.enabled()
                && direct_inspection.scene_blocker == Some("pending_or_unpublished_work"))
                .then_some(direct_inspection.candidate_surface_id).flatten();
            let allow_new_preparation = root.is_some()
                && worker_mode && kms_commit_worker.is_some()
                && direct_fallback_tracker.is_none()
                && !scanout.direct_scanout_inhibited()
                && !pending_interactive_visual_work
                && direct_inspection.cursor_direct_compatible
                && !direct_inspection.atomic_primary_commit_pending
                && !scanout.ready_frame_queued()
                && !scanout.output_render_in_progress()
                && matches!(scheduler_decision, SchedulerDecision::Idle | SchedulerDecision::WaitForRefresh | SchedulerDecision::WaitForBuffer);
            // Use a fresh monotonic clock sample, not the earlier scheduler
            // observation. No new timer is armed by this advisory deadline.
            let deadline = if allow_new_preparation {
                let next = frame_scheduler.next_deadline_ns();
                let target_deadline = scheduled_presentation_target.or(*render_latch_target)
                    .map(|target| target.render_start_deadline().get());
                let earliest = next.into_iter().chain(target_deadline).min();
                let now = std::time::Instant::now();
                match monotonic_now_ns() {
                    Ok(ns) => earliest.map(|at| {
                        now.checked_add(Duration::from_nanos(at.saturating_sub(ns)))
                            .unwrap_or(now)
                    }),
                    Err(_) => Some(now), // no trustworthy clock: no speculation
                }
            } else { None };
            scanout.prepare_pending_direct(server, root, target.width, target.height,
                direct_inspection.inspected_candidate.as_ref(), allow_new_preparation, deadline);
        }
        if scaled_probe_enabled && direct_inspection.buffer_size_mismatch_rejection {
            scaled_primary_probe.record_buffer_size_mismatch_rejection();
        }
        if scaled_probe_enabled
            && let Some(candidate) = direct_inspection.scaled_probe_candidate.as_ref()
        {
            let atomic_pipeline = match &kms_backend.backend {
                oblivion_one::native::kms::KmsDisplayBackend::Atomic(backend) => {
                    Some(&backend.discovery().pipeline)
                }
                oblivion_one::native::kms::KmsDisplayBackend::Legacy(_) => None,
            };
            let safe_to_probe = worker_mode
                && kms_commit_worker.is_some()
                && !direct_inspection.atomic_primary_commit_pending
                && scanout.pending_page_flip_token().is_none()
                && !scanout.ready_frame_queued()
                && !scanout.output_render_in_progress()
                && !pending_frame_work
                && !pending_interactive_visual_work;
            let worker_available = worker_mode && kms_commit_worker.is_some();
            run_scaled_probe_candidate(
                scaled_primary_probe,
                scanout,
                kms_commit_worker.as_ref(),
                candidate,
                *output_id,
                *drm_session_generation,
                *output_epoch,
                atomic_pipeline,
                target.width,
                target.height,
                confirmed_kms_presentation.content_type,
                atomic_cursor
                    .as_ref()
                    .filter(|cursor| cursor.current().visible)
                    .map(|cursor| {
                        CursorAtomicValidationKey::from_state(
                            cursor.current(),
                            cursor.plane.plane_id,
                        )
                    }),
                worker_available,
                safe_to_probe,
            );
        }
        let cursor_direct_compatible = direct_inspection.cursor_direct_compatible;
        let atomic_primary_commit_pending = direct_inspection.atomic_primary_commit_pending;
        let direct_candidate_changed = direct_inspection.direct_candidate_changed;
        let direct_candidate_eligible = direct_inspection.direct_candidate_eligible;
        // A rejected direct transaction must recover through a physically
        // presented composed primary, not immediately retry the same KMS lane.
        let primary_visual_work_pending = direct_inspection.primary_visual_work_pending
            || pending_interactive_visual_work
            || direct_recovery_pending;
        let composition_required = direct_inspection.composition_required
            || pending_interactive_visual_work
            || direct_recovery_pending;
        if scanout.ready_frame_queued()
            && direct_scanout_preference.enabled()
            && cursor_direct_compatible
            && direct_candidate_eligible
            && !composition_required
            && let Some(direct_key) = direct_inspection.candidate_key
        {
            log_prepared_primary_arbitration(
                perf,
                pipeline_snapshot.as_ref(),
                output_transactions,
                direct_key,
                cursor_direct_compatible,
                composition_required,
            );
        }
        let (can_queue_worker_cursor, sidecar_opportunity) = cursor_worker_opportunities(
            worker_mode,
            kms_commit_worker.as_ref(),
            atomic_commit_arbiter,
            runtime_plane_plan
                .as_ref()
                .and_then(|plan| plan.attachable_primary),
        );
        let atomic_commit_blocks_cursor = atomic_primary_commit_pending && !can_queue_worker_cursor;
        let primary_work_for_cursor = (primary_visual_work_pending && !sidecar_opportunity)
            || direct_candidate_changed
            || atomic_commit_blocks_cursor
            || scanout.ready_frame_queued();
        let cursor_disposition = if cursor_state_changed {
            let queued_kind = atomic_commit_arbiter.worker_queued_kind();
            let submitted_kind = atomic_commit_arbiter.kernel_submitted_kind();
            let primary_state = NativeCursorPrimaryState {
                primary_scene_work_pending: primary_work_for_cursor,
                ready_primary_carrier_attachable: sidecar_opportunity,
                primary_target_owned: super::frame::cursor_primary_target_owned(
                    scanout.ready_frame_queued(),
                    scanout.output_render_in_progress() || scanout.render_worker_busy(),
                    scheduled_presentation_target.is_some() || render_latch_target.is_some(),
                    false,
                ),
                primary_worker_queued: queued_kind.is_some_and(|kind| {
                    matches!(
                        kind,
                        AtomicCommitKind::CompositedPrimary { .. }
                            | AtomicCommitKind::DirectPrimary { .. }
                    )
                }),
                primary_kernel_submitted: submitted_kind.is_some_and(|kind| {
                    matches!(
                        kind,
                        AtomicCommitKind::CompositedPrimary { .. }
                            | AtomicCommitKind::DirectPrimary { .. }
                    )
                }),
                independent_kms_admission: (!atomic_commit_arbiter.atomic_commit_pending()
                    || can_queue_worker_cursor)
                    && !scanout.ready_frame_queued()
                    && (!worker_mode || worker_queue_available || can_queue_worker_cursor),
                physical_admission: cursor_output_arbitration.physical_admission_for_transport(
                    *kms_commit_worker_transport,
                    scheduler_now.get(),
                ),
            };
            let disposition = cursor_output_disposition_for_primary_state(
                cursor_output_arbitration,
                *cursor_scheduling_policy,
                scheduler_now.get(),
                primary_state,
                cursor_plane_update_usable,
            );
            cursor_responsiveness.record_arbitration_evidence(
                cycle.cursor_motion_sample_id,
                *output_id,
                cursor_output_arbitration
                    .pending()
                    .then_some(cursor_output_arbitration.desired_epoch()),
                scheduler_now.get(),
                *cursor_scheduling_policy,
                cursor_output_arbitration,
                primary_state,
                cursor_output_arbitration
                    .service_opportunity()
                    .or(cursor_service_opportunity),
                disposition,
            );
            disposition
        } else {
            NativeCursorOutputDisposition::Noop
        };
        let auto_independent_service_due = *cursor_scheduling_policy
            == super::frame::NativeCursorSchedulingPolicy::Auto
            && cursor_disposition == NativeCursorOutputDisposition::SubmitPlaneDelta;
        let plane_delta_allowed =
            cursor_disposition == NativeCursorOutputDisposition::SubmitPlaneDelta;
        let presentation_path = plan_native_presentation_path(NativePresentationPlanInput {
            direct_active: presented_planes
                .primary
                .is_some_and(|assignment| assignment.is_direct())
                && !pending_interactive_visual_work,
            direct_candidate_changed,
            direct_candidate_eligible,
            primary_visual_work_pending: direct_recovery_pending
                || scanout.has_staged_gpu_screencopy()
                || (primary_visual_work_pending
                    && !sidecar_opportunity
                    && !auto_independent_service_due),
            cursor_changed: cursor_state_changed,
            cursor_hardware_usable,
            cursor_visible,
            composition_required: direct_recovery_pending
                || scanout.has_staged_gpu_screencopy()
                || (composition_required && !auto_independent_service_due),
            atomic_commit_pending: atomic_commit_blocks_cursor,
            plane_delta_allowed,
            render_ahead_requested: scheduler_decision == SchedulerDecision::RenderAhead,
        });
        let plane_delta_deferred = cursor_state_changed
            && !primary_visual_work_pending
            && !plane_delta_allowed
            && !scanout.ready_frame_queued();
        if plane_delta_deferred {
            frame_scheduler.note_immediate_completion();
            scheduler_decision = SchedulerDecision::Idle;
        }
        let decision_before_direct_suppression = scheduler_decision;
        suppress_direct_render_ahead(presentation_path, &mut scheduler_decision, scanout, perf);
        if vrr_overlap_intent.is_some() && scheduler_decision == SchedulerDecision::Render {
            scheduler_decision = SchedulerDecision::WaitForPageFlip;
        }
        // IdleDirect turns Render into WaitForPageFlip with no flip pending:
        // it waits for the client's next buffer. Tell the wake plan, which
        // otherwise keeps requesting Render immediately and spins.
        if presentation_path == NativePresentationPath::IdleDirect
            && scheduler_decision != decision_before_direct_suppression
        {
            *direct_render_retry_deadline_ns = Some(super::metrics::direct_render_retry_deadline(
                monotonic_now_ns()?,
                presentation_timing.mode().refresh_interval_ns(),
            ));
        }
        if let Some((direct_phase, suppressed_decision)) =
            suppress_composited_render_while_direct_pending(
                atomic_commit_arbiter,
                &mut scheduler_decision,
                queued_redraw_requested,
            )
        {
            scanout.note_direct_composited_render_ahead_suppressed();
            let decision_name = match suppressed_decision {
                SchedulerDecision::Render => "render",
                SchedulerDecision::RenderAhead => "render_ahead",
                _ => unreachable!("only render decisions are suppressed here"),
            };
            perf.log("direct_scanout", || {
                vec![
                    NativePerfField::str(
                        "event",
                        "suppressed_composited_render_while_direct_pending",
                    ),
                    NativePerfField::str("direct_phase", direct_phase.as_str()),
                    NativePerfField::str("decision", decision_name),
                ]
            });
        }
        let direct_admission_trace = if presentation_trace.enabled()
            && direct_scanout_preference.enabled()
            && (fullscreen_metrics.fullscreen_composition_active
                || direct_inspection.candidate_surface_id.is_some()
                || direct_candidate_eligible)
        {
            let snapshot = DirectAdmissionTrace {
                output_id: *output_id,
                scene_generation: server.scene_render_generation(),
                surface_id: direct_inspection.candidate_surface_id,
                content_epoch: direct_inspection
                    .candidate_key
                    .map(|key| key.content.content_epoch.get()),
                scene_blocker: direct_inspection.scene_blocker,
                scheduler: scheduler_decision,
                candidate_changed: direct_candidate_changed,
                candidate_eligible: direct_candidate_eligible,
                cursor_compatible: cursor_direct_compatible,
                atomic_pending: atomic_commit_arbiter.atomic_commit_pending(),
                scene_changed,
                composition_required,
            };
            presentation_trace.push(PresentationTransactionEvent::DirectAdmission {
                timestamp_ns: scheduler_now.get(),
                snapshot,
                stage: "scheduler",
                reason: if matches!(
                    scheduler_decision,
                    SchedulerDecision::Render | SchedulerDecision::RenderAhead
                ) {
                    "render_decision"
                } else {
                    "not_render_decision"
                },
            });
            Some(snapshot)
        } else {
            None
        };
        // A cursor service can mutate protocol work and presented state even
        // if the scheduler subsequently selects primary rendering.
        let mut cursor_service_intervened = false;
        if presentation_path == NativePresentationPath::PlaneDelta
            && let Some(cursor) = atomic_cursor.as_mut()
            && (!atomic_commit_arbiter.atomic_commit_pending() || can_queue_worker_cursor)
            && !scanout.ready_frame_queued()
            && (*cursor_scheduling_policy != super::frame::NativeCursorSchedulingPolicy::Auto
                || cursor_output_arbitration.service_opportunity().is_some()
                || cursor_service_opportunity.is_some())
        {
            let desired = effective_cursor.clone();
            let cursor_opportunity =
                if *cursor_scheduling_policy == super::frame::NativeCursorSchedulingPolicy::Auto {
                    cursor_output_arbitration
                        .service_opportunity()
                        .or(cursor_target_opportunity)
                } else {
                    cursor_target_opportunity
                };
            let opportunity = cursor_opportunity.ok_or_else(|| {
                io::Error::other("cursor-only Atomic output has no reachable KMS opportunity")
            })?;
            let (cursor_target, cursor_submit_window) =
                (opportunity.target, Some(opportunity.submit_window));
            #[rustfmt::skip] let validation_base = require_validation_base!(validation_base_context, queued_redraw_requested);
            let cursor_pending_since_ns = cursor_output_arbitration.pending_since_ns();
            cursor_service_intervened = true;
            let Some(decision) = present_cursor_for_presentation(
                worker_mode,
                kms_commit_worker.as_ref(),
                kms_backend,
                cursor,
                cursor_timing,
                desired,
                atomic_commit_arbiter,
                output_transactions,
                presentation_trace,
                cursor_target,
                cursor_submit_window,
                target.crtc_id,
                output_epoch.get(),
                pacing_mode,
                cursor_epoch,
                validation_base,
                last_submitted_cursor_epoch,
                cursor_output_arbitration,
                frame_scheduler,
                pacing_now_ns,
                perf,
                client_surface_content_active,
                cursor_render_mode,
                server,
                &mut effective_cursor,
                queued_redraw_requested,
                last_client_cursor_damage,
                last_software_cursor_damage,
                current_client_cursor_damage,
                current_software_cursor_damage,
                runtime_plane_plan.as_ref(),
                cursor_reveal_trace,
                *confirmed_kms_presentation,
            )?
            else {
                *queued_redraw_requested = true;
                {
                    super::busy_loop::note_cycle_exit(line!());
                    return Ok(());
                }
            };
            // A rejected hardware update changes delivery, visibility revision,
            // and primary damage. Never render using the old frozen plan.
            if decision == SchedulerDecision::Render {
                *queued_redraw_requested = true;
                super::busy_loop::note_cycle_exit(line!());
                return Ok(());
            }
            vrr_cadence.note_cursor_plane_delta_submitted(cursor_pending_since_ns);
            scheduler_decision = decision;
        }
        let can_queue_worker_next = super::presentation_worker::can_queue_worker_primary(
            worker_mode,
            scheduler_decision,
            pipeline_snapshot.as_ref(),
            kms_commit_worker.as_ref(),
        );
        scheduler_decision = oblivion_one::native::scheduler::apply_atomic_commit_lane_guard(
            scheduler_decision,
            atomic_commit_arbiter.atomic_commit_pending(),
            can_queue_worker_next,
        );
        super::busy_loop::note_cycle_decision(scheduler_decision);
        if pending_interactive_visual_work {
            server.record_interactive_scheduler_decision();
        }
        if matches!(
            scheduler_decision,
            SchedulerDecision::Render | SchedulerDecision::RenderAhead
        ) {
            let scheduler_visual_work = frame_scheduler.visual_work_queued();
            let pacing_active = frame_pacing.active.is_some();
            // A plain Render needs only the pacing owner: begin_render_attempt
            // rejects a missing one, and that used to end the session.
            let ownership_broken = if scheduler_decision == SchedulerDecision::RenderAhead {
                !scheduler_visual_work
                    || ((vrr_overlap_intent.is_none() || frame_pacing.enabled()) && !pacing_active)
            } else {
                frame_pacing.enabled() && !pacing_active
            };
            if ownership_broken {
                frame_pacing.log(
                    "render_admission_ownership_violation",
                    vec![
                        PacingField::bool("scheduler_visual_work", scheduler_visual_work),
                        PacingField::option_u64(
                            "pacing_active",
                            frame_pacing.active.map(NativeOutputFrameId::get),
                        ),
                        PacingField::bool(
                            "worker_reservation_present",
                            frame_pacing.worker_reservation_present(),
                        ),
                        PacingField::bool(
                            "active_worker_owned",
                            frame_pacing.active_worker_owned(),
                        ),
                        PacingField::bool("queued_redraw_requested", *queued_redraw_requested),
                        PacingField::u64("render_generation", render_generation),
                    ],
                );
                // A broken pairing used to end the session. Re-pair both
                // owners through the canonical path; if a render-worker owner
                // still prevents that, retry the visual work next cycle.
                eprintln!(
                    "typhon pacing: event=render_admission_ownership_recovery decision={scheduler_decision:?} scheduler_visual_work={scheduler_visual_work} pacing_active={pacing_active} worker_reservation_present={} active_worker_owned={} queued_redraw_requested={} render_generation={render_generation}",
                    frame_pacing.worker_reservation_present(),
                    frame_pacing.active_worker_owned(),
                    *queued_redraw_requested,
                );
                if queue_visual_work(
                    frame_pacing,
                    frame_scheduler,
                    pacing_now_ns,
                    render_generation,
                    NativeVisualWorkQueueReason::OwnershipRecovery,
                )
                .is_err()
                {
                    *queued_redraw_requested = true;
                    {
                        super::busy_loop::note_cycle_exit(line!());
                        return Ok(());
                    }
                }
            }
        }
        if matches!(
            scheduler_decision,
            SchedulerDecision::SubmitReady | SchedulerDecision::SubmitReadyLate
        ) {
            if let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut **scanout
                && let Some(owner) = explicit.swapchain()?.ready_identity()
                && owner
                    .reservation
                    .variable()
                    .is_some_and(|reservation| reservation.prepared_with_overlap())
            {
                let rejection =
                    if !worker_mode || *triple_buffer_policy == AdaptiveTripleBufferPolicy::Off {
                        Some("transport_or_buffer_policy_changed")
                    } else if vrr_cadence.floor_transition_unstable(scheduler_now.get()) {
                        Some("floor_transition_guard")
                    } else if cursor_state_changed
                        || cursor_work_pending
                        || client_cursor_software_work
                        || workspace_animation_work
                        || effect_demand.continuous_visible
                    {
                        Some("new_interactive_or_animated_work")
                    } else {
                        super::presentation_ready::vrr_overlap_rejection(
                            explicit,
                            output_transactions,
                            owner,
                            server,
                            *confirmed_kms_presentation,
                            output_epoch.get(),
                            vrr_policy,
                            vrr_cadence.presentation_cadence_unstable(),
                        )
                    };
                if let Some(reason) = rejection {
                    let now = MonotonicTimestampNs::new(monotonic_now_ns()?);
                    perf.log("native.vrr_render_ahead", || {
                        vec![
                            NativePerfField::str("action", "abandoned_before_submit"),
                            NativePerfField::str("reason", reason),
                            NativePerfField::u64("transaction_id", owner.transaction_id.get()),
                        ]
                    });
                    super::cycle::abandon_overtaken_ready(
                        explicit,
                        owner,
                        *output_epoch,
                        scene_history,
                        frame_pacing,
                        frame_scheduler,
                        server,
                        output_transactions,
                        now,
                        Some(vrr_cadence),
                    )?;
                    super::cycle::recover_or_arm_suspended_output_ownership(
                        explicit,
                        event_loop,
                        output_render_fence_token,
                    )?;
                    queue_visual_work(
                        frame_pacing,
                        frame_scheduler,
                        now.get(),
                        render_generation,
                        NativeVisualWorkQueueReason::OwnershipRecovery,
                    )?;
                    *queued_redraw_requested = true;
                    super::busy_loop::note_cycle_exit(line!());
                    return Ok(());
                }
            }
            // Explicit Atomic submission already owns its target. Planning a
            // compatibility window here can count a rejection for a window
            // that submit_ready_frame will never use.
            let compatibility_target = if explicit_output {
                None
            } else {
                (*scheduled_presentation_target)
                    .or_else(|| {
                        pending_target.and_then(|pending_target| {
                            presentation_deadline.reactive_target_after(
                                scheduler_now,
                                predicted_total_cost,
                                pending_target,
                            )
                        })
                    })
                    .or_else(|| {
                        presentation_deadline.reactive_target(scheduler_now, predicted_total_cost)
                    })
            };
            let compatibility_submit_window = compatibility_target.and_then(|target| {
                match presentation_timing.submit_window(
                    target.presentation_time.get(),
                    target.submit_not_before().get(),
                    prediction.kms_dispatch_budget_ns,
                ) {
                    Ok(window) => Some(window),
                    Err(error) => {
                        if presentation_trace.enabled() {
                            presentation_trace.record_target_rejected(
                                *output_id,
                                scheduler_now.get(),
                                target,
                                PresentationTargetRejection::ReadySubmitWindow(error),
                            );
                        }
                        presentation_timing.record_unreachable_target();
                        None
                    }
                }
            });
            let ready_handoff_started_at_ns =
                slow_cycle_enabled.then(monotonic_now_ns).transpose()?;
            let ready_vrr_policy = if matches!(&**scanout, NativeScanoutBackend::AtomicEglGbm(_)) {
                vrr_policy
            } else {
                compatibility_vrr_policy
            };
            let ready_submission = super::presentation_ready::submit_ready_frame(
                scheduler_decision,
                worker_mode,
                kms_commit_worker.as_ref(),
                server,
                kms_backend,
                scanout,
                target.crtc_id,
                output_epoch.get(),
                mode_label,
                output_refresh_rate.rounded_hz(),
                compatibility_target,
                compatibility_submit_window,
                render_generation,
                effective_cursor.as_ref(),
                cursor_epoch,
                *cursor_render_mode,
                planned_cursor_delivery,
                atomic_cursor,
                cursor_output_arbitration,
                last_submitted_cursor_epoch,
                frame_scheduler,
                frame_pacing,
                output_render_fence_token,
                event_loop,
                atomic_commit_arbiter,
                output_transactions,
                presentation_trace,
                cursor_reveal_trace,
                pacing_mode,
                *presented_planes,
                scene_history,
                frame_index,
                &mut frame_submitted,
                perf,
                ready_vrr_policy,
                #[cfg(test)]
                native_io_recorder,
            )?;
            if let Some(start_ns) = ready_handoff_started_at_ns {
                slow_cycle_trace.record_phase(
                    SlowCyclePhase::ReadyFrameKmsHandoff,
                    start_ns,
                    monotonic_now_ns()?,
                );
            }
            match ready_submission {
                super::presentation_ready::ReadySubmissionResult::Submitted => {}
                super::presentation_ready::ReadySubmissionResult::Unavailable => {
                    presentation_deadline.clear_scheduled_target();
                    *scheduled_presentation_target = None;
                    *queued_redraw_requested = true;
                    {
                        super::busy_loop::note_cycle_exit(line!());
                        return Ok(());
                    }
                }
                super::presentation_ready::ReadySubmissionResult::AdmissionDeferred => {
                    super::busy_loop::note_cycle_exit(line!());
                    return Ok(());
                }
                super::presentation_ready::ReadySubmissionResult::VariableRetryRequired
                | super::presentation_ready::ReadySubmissionResult::SplitRetryRequired
                | super::presentation_ready::ReadySubmissionResult::PolicyRetryRequired => {
                    presentation_deadline.clear_scheduled_target();
                    *scheduled_presentation_target = None;
                    *queued_redraw_requested = true;
                    {
                        super::busy_loop::note_cycle_exit(line!());
                        return Ok(());
                    }
                }
            }
        } else if matches!(
            scheduler_decision,
            SchedulerDecision::Render | SchedulerDecision::RenderAhead
        ) {
            let worker_busy = scanout.render_worker_busy();
            if primary_render_admission_blocked(
                worker_busy,
                pending_render_worker_completion.is_some(),
                *render_worker_admission_stopped,
            ) {
                if worker_busy {
                    // Ready-frame/KMS service above remains live. Only new
                    // primary preparation is coalesced while the sole render
                    // slot belongs to the worker.
                    *queued_redraw_requested = true;
                    *render_demand_coalesced_count =
                        render_demand_coalesced_count.saturating_add(1);
                }
                {
                    super::busy_loop::note_cycle_exit(line!());
                    return Ok(());
                }
            }
            // Admission consumes the latch, including a render forced earlier
            // by another valid scheduler path.
            *render_latch_target = None;
            let render_ahead = scheduler_decision == SchedulerDecision::RenderAhead;
            let vrr_render_ahead = render_ahead && vrr_overlap_intent.is_some();
            let fixed_render_ahead = render_ahead && !vrr_render_ahead;
            let mut direct_submitted = false;
            let mut direct_suppressed = false;
            let preadmitted_explicit_render = if pending_interactive_visual_work && explicit_output
            {
                let frame_target = scheduled_presentation_target
                    .take()
                    .or_else(|| {
                        let now = MonotonicTimestampNs::new(monotonic_now_ns().ok()?);
                        fresh_composited_reactive_target(
                            presentation_deadline,
                            pending_target,
                            now,
                            predicted_total_cost,
                            if reactive_presentation_candidate {
                                0
                            } else {
                                prediction.p90_recent_render_ns
                            },
                            presentation_timing.apply_guard_ns(),
                        )
                    })
                    .ok_or_else(|| {
                        frame_pacing.cancel_unsubmitted_render();
                        io::Error::other(
                            "explicit Atomic render started without a presentation target",
                        )
                    })?;
                let submit_window = match presentation_timing.submit_window(
                    frame_target.presentation_time.get(),
                    frame_target.submit_not_before().get(),
                    prediction.kms_dispatch_budget_ns,
                ) {
                    Ok(window) => window,
                    Err(error) => {
                        if presentation_trace.enabled() {
                            presentation_trace.record_target_rejected(
                                *output_id,
                                scheduler_now.get(),
                                frame_target,
                                PresentationTargetRejection::RenderSubmitWindow(error),
                            );
                        }
                        presentation_timing.record_unreachable_target();
                        presentation_deadline.clear_scheduled_target();
                        frame_pacing.cancel_unsubmitted_render();
                        *queued_redraw_requested = true;
                        {
                            super::busy_loop::note_cycle_exit(line!());
                            return Ok(());
                        }
                    }
                };
                let frozen_cursor = freeze_cursor_assignment_for_protected_render(
                    effective_cursor.as_ref(), cursor_epoch, atomic_cursor.as_ref(),
                    presented_planes.cursor, runtime_plane_plan.as_ref(),
                    super::cycle::pre_ready_cursor_bypass_enabled()
                        && super::cycle::ready_primary_reordering_enabled()
                        && worker_mode && scanout.render_worker_active() && modern_color.is_none()
                        && !render_ahead && !reactive_presentation_candidate && !direct_recovery_pending
                        && frame_target.is_binding() && !frame_target.estimated
                        && presentation_deadline.is_current(frame_target)
                        && confirmed_kms_presentation.mode == OutputPresentationMode::Vsync
                        && confirmed_kms_presentation.output_generation == output_epoch.get()
                        && !atomic_commit_arbiter.atomic_commit_pending()
                        && !cursor_output_arbitration.pending()
                        && *cursor_scheduling_policy == super::frame::NativeCursorSchedulingPolicy::Auto
                        && server.cursor_reveal_authority().is_none()
                        && matches!(server.cursor_presentation(), oblivion_one::compositor::CursorPresentation::Theme(_) | oblivion_one::compositor::CursorPresentation::ClientShape(_))
                        && super::cycle::protected_render_has_cursor_headroom(
                            kms_commit_worker.as_ref(), presentation_deadline, cursor_timing,
                            frame_target, submit_window, output_epoch.get(),
                            MonotonicTimestampNs::new(monotonic_now_ns()?),
                        ),
                )?;
                trace_cursor_freeze(
                    server,
                    atomic_cursor.as_ref(),
                    frozen_cursor.0.as_ref(),
                    frozen_cursor.1.as_ref(),
                );
                let frozen_cursor_trace_reveal = frozen_cursor_trace_for_render(
                    server,
                    atomic_cursor.as_ref(),
                    effective_cursor.as_ref(),
                    primary_cursor,
                    cursor_epoch,
                    planned_cursor_delivery,
                );
                Some((
                    frame_target,
                    submit_window,
                    frozen_cursor,
                    frozen_cursor_trace_reveal,
                ))
            } else {
                None
            };
            let interactive_visual_applied = if pending_interactive_visual_work
                && interactive_visual_render_admission_allowed(
                    scheduler_decision,
                    presentation_path,
                ) {
                server.flush_pending_interactive_visual_state_for_render_admission(render_ahead)
            } else {
                false
            };
            #[rustfmt::skip] let (render_generation, scene_generation, scene_changed, pending_frame_work) = refreshed_published_state(server, *last_rendered_scene_generation);
            let direct_gate = !render_ahead
                && !direct_recovery_pending
                && direct_scanout_preference.enabled()
                && (!cursor_visible || *cursor_render_mode == NativeCursorRenderMode::Hardware)
                && cursor_direct_compatible
                && !atomic_commit_arbiter.atomic_commit_pending()
                && !scanout.ready_frame_queued()
                && !scanout.output_render_in_progress()
                && !scanout.direct_scanout_inhibited()
                && !pending_interactive_visual_work
                && direct_candidate_changed
                // A Some -> None transition requests composition, not a
                // fresh direct attempt. The backend still revalidates the
                // positive candidate before taking any ownership.
                && direct_candidate_eligible
                && direct_inspection.candidate_key.is_some();
            if let Some(snapshot) = direct_admission_trace {
                let reason = if direct_gate {
                    "eligible"
                } else if render_ahead {
                    "render_ahead"
                } else if direct_recovery_pending {
                    "awaiting_composited_recovery"
                } else if !direct_scanout_preference.enabled() {
                    "policy_disabled"
                } else if cursor_visible && *cursor_render_mode != NativeCursorRenderMode::Hardware
                {
                    "cursor_not_hardware"
                } else if !cursor_direct_compatible {
                    "cursor_incompatible"
                } else if atomic_commit_arbiter.atomic_commit_pending() {
                    "atomic_pending"
                } else if scanout.ready_frame_queued() {
                    "ready_frame_queued"
                } else if scanout.output_render_in_progress() {
                    "render_in_progress"
                } else if scanout.direct_scanout_inhibited() {
                    "direct_inhibited"
                } else if pending_interactive_visual_work {
                    "interactive_work"
                } else if !direct_candidate_changed {
                    "candidate_unchanged"
                } else if !direct_candidate_eligible {
                    "scene_ineligible"
                } else {
                    "candidate_key_missing"
                };
                presentation_trace.push(PresentationTransactionEvent::DirectAdmission {
                    timestamp_ns: monotonic_now_ns().unwrap_or(scheduler_now.get()),
                    snapshot: DirectAdmissionTrace {
                        scene_generation,
                        scene_changed,
                        ..snapshot
                    },
                    stage: "render_gate",
                    reason,
                });
            }
            if direct_gate {
                let variable_reservation = (|| {
                    use crate::native_output::presentation::transaction::VariablePresentationReservation;
                    use oblivion_one::native::buffering::PresentationOpportunity;
                    use oblivion_one::native::vrr_window::{VrrWindowPlanInput, VrrWindowPlanner};
                    // Do not take a physical opportunity away from any
                    // existing fixed, pending, or protocol-timed owner.
                    if !adaptive_sync_candidate
                        || async_candidate
                        || confirmed_kms_presentation.mode != OutputPresentationMode::AdaptiveSync
                        || !confirmed_kms_presentation.vrr_request_confirmed_for(output_epoch.get())
                        || pacing_mode != NativeOutputPacingMode::ReactiveDouble
                        || desired_credit != 1
                        || scheduled_presentation_target.is_some()
                        || presentation_deadline.scheduled_target().is_some()
                        || pending_target.is_some()
                        || server.has_active_commit_timing_ownership()
                        || scanout.page_flip_pending()
                        || scanout.render_worker_busy()
                        || pending_render_worker_completion.is_some()
                        || *render_worker_admission_stopped
                    {
                        return None;
                    }
                    let anchor = last_primary_presented_at_ns
                        .map(MonotonicTimestampNs::new)?
                        .max(presentation_deadline.last_presented_at()?);
                    let now = MonotonicTimestampNs::new(monotonic_now_ns().ok()?);
                    let opportunity = presentation_deadline.next_variable_opportunity_id()?;
                    let timing = VrrWindowPlanner::plan(VrrWindowPlanInput {
                        anchor,
                        now,
                        not_before: None,
                        shortest_interval: Duration::from_nanos(output_refresh_rate.interval_ns()),
                        longest_interval: vrr_cadence.longest_interval(),
                    })?;
                    VariablePresentationReservation::try_new(
                        PresentationOpportunity::new(opportunity, timing),
                        PresentationTargetReason::ReactiveDouble,
                    )
                })();
                let direct_target = scheduled_presentation_target.or_else(|| {
                    let now = MonotonicTimestampNs::new(monotonic_now_ns().ok()?);
                    let target = reactive_or_commit_timing_target(
                        presentation_deadline,
                        None,
                        pending_target,
                        now,
                        predicted_total_cost,
                    )?;
                    // As for fresh composition: when the next refresh's submit
                    // window has closed, aim at the first refresh that can
                    // still be committed. Giving up here would hand an
                    // eligible scanout frame to the GPU for the same refresh.
                    first_legal_boundary_target(
                        target,
                        now,
                        predicted_total_cost,
                        presentation_timing.apply_guard_ns(),
                    )
                });
                let direct_submit_window = direct_target.map(|target| {
                    presentation_timing.submit_window(
                        target.presentation_time.get(),
                        target.submit_not_before().get(),
                        prediction.kms_dispatch_budget_ns,
                    )
                });
                let reservations = DirectReservationOptions {
                    fixed: direct_target.zip(
                        direct_submit_window
                            .as_ref()
                            .and_then(|result| result.as_ref().ok().copied()),
                    ),
                    variable: variable_reservation,
                };
                if let Some(snapshot) = direct_admission_trace {
                    let reason = match direct_submit_window.as_ref() {
                        _ if reservations.variable.is_some()
                            && worker_mode
                            && kms_commit_worker.is_some() =>
                        {
                            "variable_backend_attempt"
                        }
                        None => "target_missing",
                        Some(Err(_)) => "submit_window_rejected",
                        Some(Ok(_)) if !worker_mode => "worker_transport_disabled",
                        Some(Ok(_)) if kms_commit_worker.is_none() => "worker_missing",
                        Some(Ok(_)) => "backend_attempt",
                    };
                    presentation_trace.push(PresentationTransactionEvent::DirectAdmission {
                        timestamp_ns: monotonic_now_ns().unwrap_or(scheduler_now.get()),
                        snapshot: DirectAdmissionTrace {
                            scene_generation,
                            scene_changed,
                            ..snapshot
                        },
                        stage: "timing",
                        reason,
                    });
                }
                if (reservations.fixed.is_some() || reservations.variable.is_some())
                    && worker_mode
                    && kms_commit_worker.is_some()
                {
                    let direct_trace_snapshot = atomic_cursor.as_ref().and_then(|cursor| {
                        effective_cursor.as_ref().and_then(|state| {
                            cursor_reveal_trace_snapshot(
                                server,
                                state,
                                Some(cursor_epoch),
                                frozen_revision(effective_cursor.as_ref(), atomic_cursor.as_ref()),
                                planned_cursor_delivery,
                                Some(cursor_source_for_trace(cursor)),
                            )
                        })
                    });
                    // No event dispatch occurs on this branch. Feedback
                    // reconciliation changes allocation evidence only; the
                    // backend checks that separately against current state.
                    let inspected_candidate = (!cursor_service_intervened
                        && !pending_interactive_visual_work
                        && !interactive_visual_applied)
                        .then(|| direct_inspection.inspected_candidate.take())
                        .flatten()
                        .map(|candidate| {
                            (candidate, direct_inspection.inspected_render_generation)
                        });
                    let direct_attempt = scanout.try_direct_scanout(
                        kms_backend,
                        server,
                        output_transactions,
                        inspected_candidate,
                        reservations,
                        effective_cursor.as_ref(),
                        (planned_cursor_delivery
                            == crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware)
                            .then(|| {
                                atomic_cursor
                                    .as_ref()
                                    .and_then(NativeAtomicCursor::client_source_key)
                            })
                            .flatten(),
                        frozen_revision(effective_cursor.as_ref(), atomic_cursor.as_ref()),
                        cursor_epoch,
                        pacing_mode,
                        confirmed_kms_presentation.presentation_state_key(),
                        kms_commit_worker.as_ref(),
                        vrr_policy,
                    )?;
                    if let Some(snapshot) = direct_admission_trace {
                        let reason = match &direct_attempt {
                            DirectScanoutAttempt::Rejected(rejection) => rejection.as_str(),
                            DirectScanoutAttempt::Fallback(reason) => *reason,
                            DirectScanoutAttempt::TimingDeferred => "timing_deferred",
                            DirectScanoutAttempt::Unchanged => "same_buffer",
                            DirectScanoutAttempt::AdmissionRejected { .. } => {
                                "worker_admission_rejected"
                            }
                            DirectScanoutAttempt::WorkerQueued { .. } => "worker_job_prepared",
                        };
                        presentation_trace.push(PresentationTransactionEvent::DirectAdmission {
                            timestamp_ns: monotonic_now_ns().unwrap_or(scheduler_now.get()),
                            snapshot: DirectAdmissionTrace {
                                scene_generation,
                                scene_changed,
                                ..snapshot
                            },
                            stage: "backend",
                            reason,
                        });
                    }
                    match direct_attempt {
                        DirectScanoutAttempt::Unchanged => {
                            direct_suppressed = note_same_buffer_suppressed(perf);
                            #[rustfmt::skip] reset_after_same_buffer(server, presentation_deadline, scheduled_presentation_target);
                        }
                        #[rustfmt::skip] DirectScanoutAttempt::TimingDeferred => { super::commit_timing::defer_after_timing(presentation_deadline, scheduled_presentation_target, queued_redraw_requested); *direct_render_retry_deadline_ns = Some(super::metrics::direct_render_retry_deadline(monotonic_now_ns()?, presentation_timing.mode().refresh_interval_ns())); { super::busy_loop::note_cycle_exit(line!()); return Ok(()); } }
                        DirectScanoutAttempt::WorkerQueued {
                            transaction_id,
                            token,
                            framebuffer_id,
                            cursor_revision,
                            lease,
                            admission,
                            test_only,
                            presentation_timing: direct_presentation_timing,
                        } => {
                            // Keep primary and cursor validation independent.
                            // A late sidecar can replace the cursor requirement,
                            // but must never erase a primary requirement.
                            let test_policy = KmsCommitTestPolicy {
                                primary: test_only,
                                cursor: if atomic_cursor.as_ref().is_some_and(|cursor| {
                                    cursor.scheduled_test_policy() == KmsCursorTestPolicy::Required
                                }) {
                                    KmsTestOnlyPolicy::Required
                                } else {
                                    KmsTestOnlyPolicy::Skip
                                },
                            };
                            #[rustfmt::skip] let validation_base = require_validation_base!(validation_base_context, queued_redraw_requested);
                            let direct_result = finish_direct_worker_queued(
                                kms_commit_worker
                                    .as_ref()
                                    .expect("direct scanout requires KMS worker"),
                                scanout,
                                emergency_quarantined_worker_jobs,
                                direct_fallback_tracker,
                                server,
                                output_transactions,
                                atomic_commit_arbiter,
                                presentation_trace,
                                cursor_output_arbitration,
                                effective_cursor.as_ref(),
                                cursor_revision,
                                worker_ctx(
                                    atomic_cursor.as_ref(),
                                    frame_pacing,
                                    frame_scheduler,
                                    scene_history,
                                    &perf,
                                    validation_base,
                                    planned_cursor_delivery,
                                    primary_cursor,
                                ),
                                direct_trace_snapshot,
                                output_epoch.get(),
                                target.crtc_id,
                                scene_generation,
                                cursor_epoch,
                                last_rendered_scene_generation,
                                last_submitted_cursor_epoch,
                                frame_index,
                                &mut frame_submitted,
                                transaction_id,
                                token,
                                framebuffer_id,
                                direct_presentation_timing,
                                *lease,
                                admission,
                                test_policy,
                            )?;
                            match direct_result {
                                DirectWorkerQueueResult::Queued => {
                                    direct_submitted = true;
                                }
                                DirectWorkerQueueResult::AdmissionRejected => {
                                    let _ = DirectFallbackTracker::start(
                                        direct_fallback_tracker,
                                        transaction_id,
                                        *last_refresh_sequence,
                                        DirectFallbackReason::WorkerAdmissionRejected,
                                    );
                                }
                            }
                        }
                        DirectScanoutAttempt::AdmissionRejected {
                            transaction_id,
                            reason: _reason,
                        } => {
                            let _ = DirectFallbackTracker::start(
                                direct_fallback_tracker,
                                transaction_id,
                                *last_refresh_sequence,
                                DirectFallbackReason::WorkerAdmissionRejected,
                            );
                        }
                        DirectScanoutAttempt::Rejected(rejection) => {
                            scanout.note_direct_blocker(rejection.as_str());
                            perf.log("native.direct_scanout", || {
                                vec![
                                    NativePerfField::str("transition", "fallback"),
                                    NativePerfField::str("rejection", rejection.as_str()),
                                ]
                            });
                        }
                        DirectScanoutAttempt::Fallback(reason) => {
                            scanout.note_direct_blocker(reason);
                            perf.log("native.direct_scanout", || {
                                vec![
                                    NativePerfField::str("transition", "fallback"),
                                    NativePerfField::str("reason", reason),
                                ]
                            });
                        }
                    }
                }
            }
            if direct_submitted {
                #[rustfmt::skip] frame_pacing.log("render_complete", vec![frame_id_field(frame_pacing.active), PacingField::u64("render_generation", render_generation), PacingField::u64("gpu_draw_us", 0), PacingField::bool("direct_scanout", true)]);
            } else if direct_suppressed {
                frame_scheduler.note_immediate_completion();
                frame_completed = true;
                retire_logical_scene_generation(
                    last_rendered_scene_generation,
                    scene_generation,
                    true,
                );
                *queued_redraw_requested = false;
            } else {
                frame_pacing.note_render_decision(pacing_mode, fixed_render_ahead);
                // Admission may have failed in this cycle, after the scheduler
                // snapshot. Read the live tracker before choosing recovery.
                let direct_recovery_pending =
                    direct_fallback_tracker.is_some() || scanout.direct_must_yield();
                let effective_redraw_requested =
                    redraw_requested || *queued_redraw_requested || direct_recovery_pending;
                let render_cause = native_repaint_cause_label(
                    server.render_generation_cause(),
                    scene_changed,
                    accepted,
                    pending_frame_work,
                    effective_redraw_requested,
                );
                let scene_resolve_started_at_ns =
                    slow_cycle_enabled.then(monotonic_now_ns).transpose()?;
                super::resource_efficiency::note_scene_resolve();
                let (resolved_scene, output_damage) = resolve_scene_and_damage(
                    presented_planes
                        .primary
                        .is_some_and(|assignment| assignment.is_direct())
                        && !pending_interactive_visual_work,
                    target.width,
                    target.height,
                    scene_history,
                    &*server,
                    scheduled_presentation_target.map(|target| {
                        oblivion_one::compositor::AnimationTime::from_nanos(
                            target.presentation_time.get(),
                        )
                    }),
                    (current_client_cursor_damage, current_software_cursor_damage),
                );
                if let Some(duration_ns) = resolved_scene.effect_scene_resolution_ns {
                    cursor_responsiveness.record_effect_scene_resolution(
                        cycle.cursor_motion_sample_id,
                        duration_ns,
                        resolved_scene.effect_scene_visible_instances,
                    );
                }
                let output_damage = super::presentation_direct::direct_recovery_damage(
                    direct_recovery_pending,
                    output_damage.union_effect_region(
                        &resolved_scene.snapshot_ref().physical_effect_damage.frame_local_dirty,
                        target.width,
                        target.height,
                    ),
                    target.width,
                    target.height,
                );
                let confirmed_presentation_state =
                    confirmed_kms_presentation.presentation_state_key();
                let pending_presentation_state = output_transactions.submitted_presentation_state();
                let kms_lane_free =
                    !atomic_commit_arbiter.atomic_commit_pending() && !scanout.ready_frame_queued();
                let async_policy_inputs = AtomicAsyncPolicyInputs::new(
                    cursor_state_changed,
                    kms_lane_free,
                    confirmed_presentation_state,
                    pending_presentation_state,
                );
                let cursor_assignment_for_policy =
                    effective_cursor
                        .as_ref()
                        .map(|state| CursorPlaneAssignment::Atomic {
                            desired_epoch: cursor_epoch,
                            state: Some(state.clone()),
                        });
                let prepared_presentation = match &**scanout {
                    NativeScanoutBackend::AtomicEglGbm(explicit) => {
                        Some(explicit.prepare_composited_presentation_state(
                            server,
                            output_epoch.get(),
                            pacing_mode,
                            async_policy_inputs,
                            cursor_assignment_for_policy.as_ref(),
                            vrr_policy,
                        ))
                    }
                    _ => None,
                };
                let physical_state_may_change = prepared_presentation
                    .is_some_and(|prepared| prepared.presentation_state_transition_required);
                if let Some(start_ns) = scene_resolve_started_at_ns {
                    slow_cycle_trace.record_phase(
                        SlowCyclePhase::SceneResolveAndDamage,
                        start_ns,
                        monotonic_now_ns()?,
                    );
                }
                let primary_admission = composited_primary_admission(
                    output_damage.is_empty(),
                    effective_redraw_requested,
                    effect_demand.continuous_visible,
                    interactive_visual_applied,
                    physical_state_may_change,
                );
                if primary_admission != CompositedPrimaryAdmission::NoPrimaryWork
                    && let (Some(prepared), NativeScanoutBackend::AtomicEglGbm(explicit)) =
                        (prepared_presentation.as_ref(), &**scanout)
                {
                    explicit.record_composited_presentation_decision(prepared);
                }
                if primary_admission == CompositedPrimaryAdmission::NoPrimaryWork {
                    super::resource_efficiency::note_scene_resolve_without_primary_work();
                    let surface_damage = scene_changed.then(|| {
                        let exact_cursor_commit = cursor_render_mode
                            .is_software()
                            .then(|| server.client_cursor_render_state())
                            .flatten()
                            .map(|client_cursor| {
                                (
                                    client_cursor.surface.surface_id,
                                    client_cursor.surface.commit_sequence,
                                )
                            });
                        let surface_damage = server
                            .capture_surface_damage_presentation_for_surface_ids_and_commit(
                                resolved_scene.surface_ids(),
                                exact_cursor_commit,
                            );
                        if let Some((surface_id, _)) = exact_cursor_commit
                            && surface_damage.contains_surface_id(surface_id)
                        {
                            server.note_client_cursor_surface_sample(false);
                        }
                        surface_damage
                    });
                    drop(resolved_scene);
                    let terminal_work_expected =
                        no_visual_change_completes_cycle(scene_changed, pending_frame_work);
                    let terminal_work_completed = finish_no_primary_work(
                        perf,
                        server,
                        frame_scheduler,
                        &output_damage,
                        skipped_input_repaints,
                        tick_us,
                        pageflip_pending_at_tick,
                        input_drain_us,
                        raw_input_events,
                        coalesced_input_events,
                        pageflip_drain_us,
                        pageflip_completed,
                        cycle.present_us,
                        kms_backend,
                        scanout,
                        output_epoch.get(),
                        render_generation,
                        render_cause,
                        surface_damage,
                        pending_frame_work,
                    );
                    let logical_scene_completed = retire_logical_scene_generation(
                        last_rendered_scene_generation,
                        scene_generation,
                        scene_changed,
                    );
                    debug_assert_eq!(logical_scene_completed, scene_changed);
                    debug_assert_eq!(terminal_work_completed, terminal_work_expected);
                    debug_assert!(
                        !logical_scene_changed(*last_rendered_scene_generation, scene_generation),
                        "terminal NoVisualChange must retire the logical scene baseline"
                    );
                    frame_pacing.cancel_unsubmitted_render();
                    frame_completed = terminal_work_completed;
                    *queued_redraw_requested = false;
                    *last_software_cursor_damage = current_software_cursor_damage;
                } else {
                    let render_buffer_snapshot = scanout.buffer_snapshot();
                    if let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut **scanout {
                        let resolved_scene = resolved_scene.into_owned();
                        let mut presentation_snapshot =
                            Some(resolved_scene.presentation_snapshot.clone());
                        let prepared_presentation = prepared_presentation.ok_or_else(|| {
                            io::Error::other(
                                "explicit compositor frame has no prepared presentation state",
                            )
                        })?;
                        let commit_timing_applies = server.has_active_commit_timing_ownership();
                        let fixed_target_already_owned = scheduled_presentation_target.is_some()
                            || preadmitted_explicit_render.is_some();
                        let (prepared_reservation, frozen_cursor, frozen_cursor_trace_reveal) =
                            if let Some((
                                frame_target,
                                submit_window,
                                frozen_cursor,
                                frozen_cursor_trace_reveal,
                            )) = preadmitted_explicit_render
                            {
                                (
                                    PreparedCompositedReservation::Fixed {
                                        target: frame_target,
                                        submit_window,
                                    },
                                    frozen_cursor,
                                    frozen_cursor_trace_reveal,
                                )
                            } else {
                                let variable_reservation = plan_composited_variable_reservation(
                                    prepared_presentation,
                                    VariableCompositedAdmission {
                                        reactive_double: pacing_mode
                                            == NativeOutputPacingMode::ReactiveDouble,
                                        desired_credit_one: desired_credit == 1,
                                        render_ahead,
                                        fixed_target_owned: fixed_target_already_owned,
                                        commit_timing_applies,
                                        deferred_o1: render_ahead,
                                    },
                                    presentation_deadline,
                                    last_primary_presented_at_ns.map(MonotonicTimestampNs::new),
                                    MonotonicTimestampNs::new(monotonic_now_ns()?),
                                    Duration::from_nanos(output_refresh_rate.interval_ns()),
                                    vrr_cadence.longest_interval(),
                                );
                                if !vrr_render_ahead {
                                    vrr_cadence.note_composited_reservation(
                                        variable_reservation.map(|_| ()),
                                    );
                                }
                                let prepared_reservation = if vrr_render_ahead {
                                    if prepared_presentation.mode
                                        != OutputPresentationMode::AdaptiveSync
                                        || !prepared_presentation.validation_accepted
                                        || !prepared_presentation.confirmed_state_matches
                                        || prepared_presentation
                                            .presentation_state_transition_required
                                        || commit_timing_applies
                                        || fixed_target_already_owned
                                    {
                                        perf.log("native.vrr_render_ahead", || {
                                            vec![
                                                NativePerfField::str(
                                                    "action",
                                                    "admission_rejected",
                                                ),
                                                NativePerfField::str(
                                                    "reason",
                                                    "resolved_presentation_changed",
                                                ),
                                            ]
                                        });
                                        *queued_redraw_requested = true;
                                        super::busy_loop::note_cycle_exit(line!());
                                        return Ok(());
                                    }
                                    PreparedCompositedReservation::DeferredVrr {
                                        intent: vrr_overlap_intent
                                            .expect("preflighted variable overlap"),
                                    }
                                } else if let Ok(reservation) = variable_reservation {
                                    PreparedCompositedReservation::Variable { reservation }
                                } else {
                                    let frame_target = scheduled_presentation_target
                                    .take()
                                    .or_else(|| {
                                        let now = MonotonicTimestampNs::new(monotonic_now_ns().ok()?);
                                        fresh_composited_reactive_target(
                                            presentation_deadline,
                                            pending_target,
                                            now,
                                            predicted_total_cost,
                                            if reactive_presentation_candidate {
                                                0
                                            } else {
                                                prediction.p90_recent_render_ns
                                            },
                                            presentation_timing.apply_guard_ns(),
                                        )
                                    })
                                    .ok_or_else(|| {
                                        frame_pacing.cancel_unsubmitted_render();
                                        io::Error::other(
                                            "explicit Atomic fixed render started without a presentation target",
                                        )
                                    })?;
                                    let submit_window = match presentation_timing.submit_window(
                                        frame_target.presentation_time.get(),
                                        frame_target.submit_not_before().get(),
                                        prediction.kms_dispatch_budget_ns,
                                    ) {
                                        Ok(window) => window,
                                        Err(error) => {
                                            if presentation_trace.enabled() {
                                                presentation_trace.record_target_rejected(
                                                    *output_id,
                                                    scheduler_now.get(),
                                                    frame_target,
                                                    PresentationTargetRejection::RenderSubmitWindow(
                                                        error,
                                                    ),
                                                );
                                            }
                                            presentation_timing.record_unreachable_target();
                                            presentation_deadline.clear_scheduled_target();
                                            frame_pacing.cancel_unsubmitted_render();
                                            *queued_redraw_requested = true;
                                            {
                                                super::busy_loop::note_cycle_exit(line!());
                                                return Ok(());
                                            }
                                        }
                                    };
                                    PreparedCompositedReservation::Fixed {
                                        target: frame_target,
                                        submit_window,
                                    }
                                };
                                let frozen_cursor = freeze_cursor_assignment_for_protected_render(
                                    effective_cursor.as_ref(), cursor_epoch, atomic_cursor.as_ref(),
                                    presented_planes.cursor, runtime_plane_plan.as_ref(),
                                    super::cycle::pre_ready_cursor_bypass_enabled()
                                        && super::cycle::ready_primary_reordering_enabled()
                                        && worker_mode && explicit.render_worker_active() && modern_color.is_none()
                                        && !render_ahead && !direct_recovery_pending
                                        && prepared_presentation.mode == OutputPresentationMode::Vsync
                                        && prepared_presentation.confirmed_state_matches
                                        && !prepared_presentation.presentation_state_transition_required
                                        && prepared_reservation.fixed_target().is_some_and(|target|
                                            target.is_binding() && !target.estimated && presentation_deadline.is_current(target))
                                        && confirmed_kms_presentation.mode == OutputPresentationMode::Vsync
                                        && confirmed_kms_presentation.output_generation == output_epoch.get()
                                        && !atomic_commit_arbiter.atomic_commit_pending()
                                        && !cursor_output_arbitration.pending()
                                        && *cursor_scheduling_policy == super::frame::NativeCursorSchedulingPolicy::Auto
                                        && server.cursor_reveal_authority().is_none()
                                        && matches!(server.cursor_presentation(), oblivion_one::compositor::CursorPresentation::Theme(_) | oblivion_one::compositor::CursorPresentation::ClientShape(_))
                                        && match prepared_reservation {
                                            PreparedCompositedReservation::Fixed { target, submit_window } =>
                                                super::cycle::protected_render_has_cursor_headroom(
                                                    kms_commit_worker.as_ref(), presentation_deadline, cursor_timing,
                                                    target, submit_window, output_epoch.get(),
                                                    MonotonicTimestampNs::new(monotonic_now_ns()?),
                                                ),
                                            _ => false,
                                        },
                                )?;
                                trace_cursor_freeze(
                                    server,
                                    atomic_cursor.as_ref(),
                                    frozen_cursor.0.as_ref(),
                                    frozen_cursor.1.as_ref(),
                                );
                                let frozen_cursor_trace_reveal = frozen_cursor_trace_for_render(
                                    server,
                                    atomic_cursor.as_ref(),
                                    effective_cursor.as_ref(),
                                    primary_cursor,
                                    cursor_epoch,
                                    planned_cursor_delivery,
                                );
                                (
                                    prepared_reservation,
                                    frozen_cursor,
                                    frozen_cursor_trace_reveal,
                                )
                            };
                        let fixed_frame_target = prepared_reservation.fixed_target();
                        let o1_admission = fixed_frame_target.map(|frame_target| {
                            admission_observation_for_frame(
                                frame_target,
                                desired_credit,
                                pipeline_snapshot
                                    .as_ref()
                                    .map_or(0, |pipeline| pipeline.future_primary_depth()),
                                o1_demand.overlap_required_ns,
                                scheduler_decision == SchedulerDecision::RenderAhead,
                            )
                        });
                        presentation_deadline.clear_scheduled_target();
                        let (cursor_assignment, frozen_cursor_plane_owner) = frozen_cursor;
                        let release_safety =
                            dmabuf_gpu_release_safety(explicit, kms_commit_worker.as_ref());
                        let dmabuf_gpu_release_lease_id = (server.pending_dmabuf_release_count()
                            > 0
                            || server.lifecycle_precapture_dmabuf_release_count() > 0)
                            .then(|| dmabuf_gpu_release_registry.allocate_lease_id())
                            .transpose()?;
                        let render_observed_at_ns = monotonic_now_ns()?;
                        let render_call_started_at_ns =
                            slow_cycle_enabled.then(monotonic_now_ns).transpose()?;
                        let mut render_phase_durations =
                            slow_cycle_enabled.then(AtomicRenderPhaseDurations::default);
                        frame_pacing
                            .begin_render_attempt(pacing_mode, fixed_render_ahead)
                            .map_err(io::Error::other)?;
                        if frame_pacing.trace_active() {
                            let render_begin_fields = build_render_begin_fields(
                                frame_pacing.active,
                                frame_pacing.active_predictive_attempt_id(),
                                render_generation,
                                render_observed_at_ns,
                                render_ahead,
                                adaptive_buffering,
                                overlap_required_ns,
                                presentation_deadline.pre_render_abandoned(),
                                &prediction,
                                refresh_interval,
                                render_buffer_snapshot,
                            );
                            frame_pacing.log("render_begin", render_begin_fields);
                        }
                        let mut cursor_damage =
                            Some((current_client_cursor_damage, current_software_cursor_damage));
                        let mut worker_outer_continuation = Some(AtomicRenderOuterContinuation {
                            scene_generation,
                            render_generation,
                            output_epoch: *output_epoch,
                            render_ahead,
                            pacing_mode,
                            can_queue_worker_next,
                            frame_target_at_admission: fixed_frame_target,
                            frame_target_sequence: fixed_frame_target
                                .map(|frame_target| frame_target.sequence),
                            frame_target_presentation_ns: fixed_frame_target
                                .map(|frame_target| frame_target.presentation_time.get()),
                            render_observed_at_ns,
                            cursor_epoch,
                            coalesced_demand_count_at_dispatch: *render_demand_coalesced_count,
                            output_width: target.width,
                            output_height: target.height,
                            o1_admission,
                            presentation_snapshot: Some(
                                presentation_snapshot
                                    .take()
                                    .expect("Atomic continuation owns presentation snapshot"),
                            ),
                            canonical_scene_evidence: resolved_scene
                                .canonical_scene_evidence
                                .clone(),
                            window_exit_evidence: resolved_scene.window_exit_evidence.clone(),
                            cursor_damage: Some(
                                cursor_damage
                                    .take()
                                    .expect("Atomic continuation owns cursor damage"),
                            ),
                        });
                        #[rustfmt::skip] let render_result = explicit.render_frame(
                            server,
                            kms_backend,
                            worker_mode && kms_commit_worker.is_some() && !direct_recovery_pending,
                            output_transactions,
                            input_state,
                            *cursor_render_mode,
                            &output_damage,
                            resolved_scene,
                            render_generation,
                            *output_epoch,
                            prepared_reservation,
                            prepared_presentation,
                            pacing_mode,
                            fixed_render_ahead,
                            preparation_credit,
                            o1_admission,
                            cursor_assignment,
                            direct_inspection
                                .candidate_key
                                .filter(|_| !composition_required && !direct_recovery_pending),
                            frozen_cursor_plan_for_render(
                                planned_cursor_delivery,
                                primary_cursor,
                                runtime_plane_plan.as_ref(),
                            ),
                            frozen_cursor_plane_owner,
                            frozen_cursor_trace_reveal,
                            release_safety,
                            dmabuf_gpu_release_lease_id,
                            render_phase_durations.as_mut(),
                        ).inspect_err(|_| {
                            frame_pacing.note_predictive_o1_failed();
                            frame_pacing.cancel_unsubmitted_render();
                        });
                        if let Some(durations) = render_phase_durations.as_ref() {
                            slow_cycle_trace.record_phase_duration(
                                SlowCyclePhase::EglContextActivation,
                                durations.egl_context_activation_ns,
                            );
                            slow_cycle_trace.record_phase_duration(
                                SlowCyclePhase::RenderTargetPreparation,
                                durations.render_target_preparation_ns,
                            );
                            slow_cycle_trace.record_phase_duration(
                                SlowCyclePhase::RenderSnapshotFreeze,
                                durations.render_snapshot_freeze_ns,
                            );
                            slow_cycle_trace.record_phase_duration(
                                SlowCyclePhase::SceneDrawing,
                                durations.scene_drawing_ns,
                            );
                            slow_cycle_trace.record_phase_duration(
                                SlowCyclePhase::NativeRenderFenceExport,
                                durations.native_render_fence_export_ns,
                            );
                        }
                        let render_outcome = render_result?;
                        if !matches!(
                            &render_outcome,
                            AtomicFrameRenderOutcome::WorkerDispatched { .. }
                        ) && let Some(start_ns) = render_call_started_at_ns
                        {
                            let render_finished_at_ns = match monotonic_now_ns() {
                                Ok(now) => now,
                                Err(error) => {
                                    frame_pacing.note_predictive_o1_failed();
                                    frame_pacing.cancel_unsubmitted_render();
                                    return Err(Box::new(error));
                                }
                            };
                            let render_call_ns = render_finished_at_ns.saturating_sub(start_ns);
                            let renderer_ns = match &render_outcome {
                                AtomicFrameRenderOutcome::WorkerDispatched { .. } => 0,
                                AtomicFrameRenderOutcome::Skipped { render_us, .. }
                                | AtomicFrameRenderOutcome::RetryPresentationState { render_us }
                                | AtomicFrameRenderOutcome::Rendered { render_us, .. }
                                | AtomicFrameRenderOutcome::LifecycleFallback {
                                    render_us, ..
                                } => render_us.saturating_mul(1_000),
                            };
                            slow_cycle_trace.record_phase_duration(
                                SlowCyclePhase::OutputTransactionPreparation,
                                render_call_ns.saturating_sub(renderer_ns),
                            );
                            slow_cycle_trace.record_phase_duration(
                                SlowCyclePhase::RendererAndFence,
                                renderer_ns,
                            );
                        }
                        match render_outcome {
                            AtomicFrameRenderOutcome::WorkerDispatched { identity, context } => {
                                frame_pacing
                                    .mark_render_worker_dispatched()
                                    .map_err(io::Error::other)?;
                                if pending_render_worker_identity.is_some()
                                    || pending_render_worker_context.is_some()
                                    || pending_render_worker_outer.is_some()
                                    || pending_render_worker_completion.is_some()
                                {
                                    return Err(io::Error::other(
                                        "Atomic render worker dispatched with a prior reactor continuation active",
                                    )
                                    .into());
                                }
                                let outer = worker_outer_continuation.take().ok_or_else(|| {
                                    io::Error::other(
                                        "worker dispatch has no owned outer presentation continuation",
                                    )
                                })?;
                                *pending_render_worker_identity = Some(identity);
                                *pending_render_worker_context = Some(context);
                                *pending_render_worker_outer = Some(outer);
                                // Consume the receipt of the scene dispatched,
                                // not whichever owner commit is live when the
                                // worker eventually returns.
                                if vrr_overlap_enabled() {
                                    vrr_cadence.secondary_hold_mut().note_owner_rendered();
                                }
                                *queued_redraw_requested = false;
                                {
                                    super::busy_loop::note_cycle_exit(line!());
                                    return Ok(());
                                }
                            }
                            nonrendered @ (AtomicFrameRenderOutcome::Skipped { .. }
                            | AtomicFrameRenderOutcome::RetryPresentationState {
                                ..
                            }
                            | AtomicFrameRenderOutcome::LifecycleFallback {
                                ..
                            }) => {
                                let outer = worker_outer_continuation.as_ref().ok_or_else(|| {
                                    io::Error::other(
                                        "Atomic render lost its non-rendered settlement context",
                                    )
                                })?;
                                settle_atomic_nonrendered_outcome(
                                    AtomicNonRenderedOutcomeContext {
                                        server: &mut *server,
                                        frame_pacing: &mut *frame_pacing,
                                        frame_scheduler: &mut *frame_scheduler,
                                        dmabuf_gpu_release_registry:
                                            &mut *dmabuf_gpu_release_registry,
                                        event_loop: &mut *event_loop,
                                        render_telemetry: &mut *render_telemetry,
                                        last_rendered_scene_generation:
                                            &mut *last_rendered_scene_generation,
                                        presentation_deadline: &mut *presentation_deadline,
                                        scheduled_presentation_target:
                                            &mut *scheduled_presentation_target,
                                        queued_redraw_requested: &mut *queued_redraw_requested,
                                        last_acquire_ready_at_ns: &mut *last_acquire_ready_at_ns,
                                        render_demand_coalesced_count:
                                            *render_demand_coalesced_count,
                                        frame_completed: &mut frame_completed,
                                        perf,
                                        release_safety,
                                        accepted_clients: Some(accepted),
                                        pending_frame_work: Some(pending_frame_work),
                                    },
                                    outer,
                                    nonrendered,
                                )?;
                            }
                            #[rustfmt::skip]
                            AtomicFrameRenderOutcome::Rendered { frame_id, transaction_id, protocol_batch_id, render_us, repaint_stats, lifecycle_snapshot, resolved_snapshot, resolved_scene_signature, render_damage_signature, repair_damage_signature, framebuffer_slot, deferred_o1_binding_advanced_intervals, deferred_o1_binding_failure } => {
                                if slow_cycle_enabled {
                                    slow_cycle_trace.note_compositor_render_us(render_us);
                                }
                                let outer = worker_outer_continuation
                                    .as_mut()
                                    .ok_or_else(|| {
                                        io::Error::other(
                                            "Atomic render lost its rendered-scene settlement context",
                                        )
                                    })?;
                                let settled = settle_atomic_rendered_outcome(
                                    AtomicRenderedOutcomeContext {
                                        explicit: &mut *explicit,
                                        server: &mut *server,
                                        frame_pacing: &mut *frame_pacing,
                                        frame_scheduler: &mut *frame_scheduler,
                                        dmabuf_gpu_release_registry:
                                            &mut *dmabuf_gpu_release_registry,
                                        event_loop: &mut *event_loop,
                                        scene_history: &mut *scene_history,
                                        presentation_trace: &mut *presentation_trace,
                                        render_telemetry: &mut *render_telemetry,
                                        frame_rendered: &mut frame_rendered,
                                        release_safety,
                                        release_lease_id: dmabuf_gpu_release_lease_id,
                                        finish_render_work_on_failure: true,
                                        atomic_commit_pending: atomic_commit_arbiter
                                            .atomic_commit_pending(),
                                    },
                                    outer,
                                    AtomicFrameRenderOutcome::Rendered {
                                        frame_id,
                                        transaction_id,
                                        protocol_batch_id,
                                        render_us,
                                        repaint_stats,
                                        lifecycle_snapshot,
                                        resolved_snapshot,
                                        resolved_scene_signature,
                                        render_damage_signature,
                                        repair_damage_signature,
                                        framebuffer_slot,
                                        deferred_o1_binding_advanced_intervals,
                                        deferred_o1_binding_failure,
                                    },
                                )?;
                                let frame_id = settled.frame_id;
                                let transaction_id = settled.transaction_id;
                                let protocol_batch_id = settled.protocol_batch_id;
                                let deferred_o1_binding_failure =
                                    settled.deferred_o1_binding_failure;
                                let ready_at_ns = settled.ready_at_ns;
                                if vrr_overlap_enabled() {
                                    vrr_cadence.secondary_hold_mut().note_owner_rendered();
                                }
                                let waits_for_target = settled.waits_for_target;
                                if vrr_render_ahead {
                                    debug_assert!(waits_for_target);
                                    perf.log("native.vrr_render_ahead", || vec![
                                        NativePerfField::str("action", "prepared"),
                                        NativePerfField::u64("transaction_id", transaction_id.get()),
                                        NativePerfField::u64("rendered_at_ns", ready_at_ns),
                                    ]);
                                }
                                let mut settled_ready_target = explicit
                                    .swapchain()?
                                    .ready_identity()
                                    .and_then(|identity| identity.fixed_target());
                                let mut deferred_o1_safely_abandoned = false;
                                if let Some(failure) = deferred_o1_binding_failure {
                                    debug_assert!(render_ahead && waits_for_target);
                                    server.note_frame_callbacks_deferred_ready(protocol_batch_id);
                                    frame_pacing.note_ready_frame(ready_at_ns, waits_for_target);
                                    frame_scheduler.note_ready_frame(settled_ready_target);
                                    let owner = explicit.swapchain()?.ready_identity().ok_or_else(
                                        || {
                                            io::Error::other(
                                                "stale deferred O1 binding has no ready frame to abandon",
                                            )
                                        },
                                    )?;
                                    match failure {
                                        DeferredO1BindingFailure::IdentityMismatch => {
                                            frame_pacing
                                                .note_predictive_unbound_abandoned_identity_physical(
                                                    Some(owner),
                                                );
                                        }
                                        DeferredO1BindingFailure::GenerationMismatch => {
                                            frame_pacing
                                                .note_predictive_unbound_abandoned_generation_physical(
                                                    Some(owner),
                                                );
                                        }
                                    }
                                    super::cycle::abandon_overtaken_ready(
                                        explicit,
                                        owner,
                                        *output_epoch,
                                        scene_history,
                                        frame_pacing,
                                        frame_scheduler,
                                        server,
                                        output_transactions,
                                        MonotonicTimestampNs::new(ready_at_ns),
                                        Some(vrr_cadence),
                                    )?;
                                    deferred_o1_safely_abandoned = true;
                                } else {
                                    if waits_for_target {
                                        server.note_frame_callbacks_deferred_ready(protocol_batch_id);
                                        frame_pacing.note_ready_frame(ready_at_ns, waits_for_target);
                                        frame_scheduler.note_ready_frame(settled_ready_target);
                                    }
                                    if settled_ready_target.is_some() {
                                        match super::presentation_ready::pull_ready_frame_into_reachable_opportunity(
                                            explicit,
                                            output_transactions,
                                            presentation_deadline,
                                            presentation_timing,
                                            frame_pacing,
                                            frame_scheduler,
                                            MonotonicTimestampNs::new(ready_at_ns),
                                            output_epoch.get(),
                                            prediction.kms_dispatch_budget_ns,
                                        )? {
                                            super::presentation_ready::ReadyPullInResult::PulledIn => {}
                                            super::presentation_ready::ReadyPullInResult::RejectedTooLate => {
                                                frame_pacing.note_ready_pull_in_rejected_too_late();
                                            }
                                            super::presentation_ready::ReadyPullInResult::RejectedOwned => {
                                                frame_pacing.note_ready_pull_in_rejected_owned();
                                            }
                                            super::presentation_ready::ReadyPullInResult::RejectedIdentity => {
                                                frame_pacing.note_ready_pull_in_rejected_identity();
                                            }
                                        }
                                        settled_ready_target = explicit
                                            .swapchain()?
                                            .ready_identity()
                                            .and_then(|identity| identity.fixed_target());
                                    }
                                    if waits_for_target && fixed_render_ahead {
                                        frame_pacing.note_predictive_unbound_ready();
                                    }
                                    if !waits_for_target {
                                    #[rustfmt::skip] let async_render_fence_ready = super::presentation_ready::ensure_async_render_fence_ready(explicit, output_transactions, transaction_id, output_render_fence_token, event_loop)?;
                                    if !async_render_fence_ready {
                                        server.note_frame_callbacks_deferred_ready(protocol_batch_id);
                                        frame_pacing.note_ready_frame(ready_at_ns, false);
                                        frame_scheduler.note_ready_frame(settled_ready_target);
                                        *queued_redraw_requested = true;
                                        { super::busy_loop::note_cycle_exit(line!()); return Ok(()); }
                                    }
                                    #[rustfmt::skip] let validation_base = require_validation_base!(validation_base_context, queued_redraw_requested);
                                    let explicit_outcome = submit_explicit_ready_for_presentation(
                                        worker_mode,
                                        kms_commit_worker.as_ref(),
                                        explicit,
                                        kms_backend,
                                        server,
                                        output_transactions,
                                        atomic_commit_arbiter,
                                        presentation_trace,
                                        transaction_id,
                                        output_epoch.get(),
                                        target.crtc_id,
                                        worker_ctx(
                                            atomic_cursor.as_ref(),
                                            frame_pacing,
                                            frame_scheduler,
                                            scene_history,
                                            &perf,
                                            validation_base,
                                            planned_cursor_delivery,
                                            primary_cursor,
                                        ),
                                        false,
                                        cursor_reveal_trace,
                                        vrr_policy,
                                    )?;
                                    let (token, framebuffer_id, transaction_id, worker_queued) =
                                        match explicit_outcome {
                                            super::presentation_worker::ExplicitReadySubmissionOutcome::Submitted {
                                                token,
                                                framebuffer_id,
                                                transaction_id,
                                                transport,
                                            } => (
                                                token,
                                                framebuffer_id,
                                                transaction_id,
                                                transport == super::presentation_worker::ExplicitSubmissionTransport::WorkerQueued,
                                            ),
                                            super::presentation_worker::ExplicitReadySubmissionOutcome::AdmissionDeferred {
                                                reason: _,
                                            } => {
                                                server.note_frame_callbacks_deferred_ready(protocol_batch_id);
                                                frame_pacing.note_ready_frame(monotonic_now_ns()?, false);
                                                frame_scheduler.note_ready_frame(settled_ready_target);
                                                { super::busy_loop::note_cycle_exit(line!()); return Ok(()); }
                                            }
                                            super::presentation_worker::ExplicitReadySubmissionOutcome::VariableRetryRequired {
                                                owner: _,
                                                rejection: _,
                                            } | super::presentation_worker::ExplicitReadySubmissionOutcome::SplitRetryRequired
                                              | super::presentation_worker::ExplicitReadySubmissionOutcome::PolicyRetryRequired => {
                                                super::cycle::recover_or_arm_suspended_output_ownership(
                                                    explicit,
                                                    event_loop,
                                                    output_render_fence_token,
                                                )?;
                                                *queued_redraw_requested = true;
                                                { super::busy_loop::note_cycle_exit(line!()); return Ok(()); }
                                            }
                                    };
                                    // This token is the presentation identity
                                    // for the rendered scene. Queue the exact
                                    // ready snapshot only after Atomic accepts
                                    // the submission, so pageflip-time damage
                                    // can resolve the actual predecessor.
                                    scene_history.queue_submission_or_error(token)?;
                            let _atomic_primary_registered = if worker_queued {
                                        true
                                    } else {
                                        register_primary_transaction(
                                            atomic_commit_arbiter,
                                            server,
                                            kms_backend.effective_kind(),
                                            token,
                                            output_epoch.get(),
                                            target.crtc_id,
                                            Some(transaction_id),
                                            *frame_index,
                                            framebuffer_id,
                                            monotonic_now_ns()?,
                                            output_transactions,
                                            presentation_trace,
                                        )?
                                    };
                                    if !worker_queued
                                        && let Some(cursor) = atomic_cursor.as_mut()
                                        && cursor.needs_submission_for(effective_cursor.as_ref())
                                        && let Some(cursor_token) = PageFlipToken::new(token)
                                    {
                                        let state = effective_cursor.clone().unwrap_or_else(|| {
                                            let mut hidden = cursor.desired().clone();
                                            hidden.visible = false;
                                            hidden.framebuffer_id = None;
                                            hidden
                                        });
                                        cursor.begin_primary_submission(cursor_token, state);
                                    }
                                    if !worker_queued {
                                        frame_pacing.note_submit(
                                            token,
                                            monotonic_now_ns()?,
                                            false,
                                            pacing_mode,
                                        );
                                    }
                                    if !worker_queued
                                        && output_render_fence_token.is_none()
                                        && let Some(fd) = super::presentation_ready::pending_timing_wake_fd(explicit)
                                    {
                                        *output_render_fence_token =
                                            Some(event_loop.register(
                                                fd,
                                                NativeEventSource::OutputRenderFence,
                                            )?);
                                    }
                                    server.complete_frame_callbacks_after_admission(
                                        protocol_batch_id,
                                        FrameCallbackAdmission::Immediate,
                                    );
                                    frame_submitted = true;
                                    *frame_index = frame_index.saturating_add(1);
                                    }
                                }
                                let fixed_render_target = explicit
                                    .swapchain()?
                                    .ready_identity()
                                    .and_then(|identity| identity.fixed_target());
                                let mut render_fields = vec![
                                    PacingField::u64("frame_id", frame_id),
                                    PacingField::option_u64(
                                        "predictive_attempt_id",
                                        frame_pacing
                                            .active_predictive_attempt_id()
                                            .map(|attempt| attempt.get()),
                                    ),
                                    PacingField::u64("output_frame_id", frame_id),
                                    PacingField::u64("render_generation", render_generation),
                                    PacingField::u64(
                                        "render_observed_at_ns",
                                        render_observed_at_ns,
                                    ),
                                    PacingField::u64("render_end_ns", ready_at_ns),
                                ];
                                if let Some(target) = fixed_render_target {
                                    render_fields.push(PacingField::u64(
                                        "target_vblank_sequence",
                                        target.sequence,
                                    ));
                                    render_fields.push(PacingField::u64(
                                        "target_presentation_ns",
                                        target.presentation_time.get(),
                                    ));
                                } else {
                                    render_fields.push(PacingField::option_u64(
                                        "target_vblank_sequence",
                                        None,
                                    ));
                                    render_fields.push(PacingField::option_u64(
                                        "target_presentation_ns",
                                        None,
                                    ));
                                }
                                render_fields.push(PacingField::bool("render_ahead", render_ahead));
                                frame_pacing.log("render_complete", render_fields);
                                *queued_redraw_requested = deferred_o1_safely_abandoned;
                                *last_rendered_scene_generation = scene_generation;
                                if !waits_for_target && !worker_mode {
                                    *last_submitted_cursor_epoch = cursor_epoch;
                                    cursor_output_arbitration.consume(cursor_epoch);
                                }
                            }
                        }
                    } else {
                        let render_observed_at_ns = monotonic_now_ns()?;
                        frame_pacing
                            .begin_render_attempt(pacing_mode, render_ahead)
                            .map_err(io::Error::other)?;
                        if frame_pacing.trace_active() {
                            let render_begin_fields = build_render_begin_fields(
                                frame_pacing.active,
                                frame_pacing.active_predictive_attempt_id(),
                                render_generation,
                                render_observed_at_ns,
                                render_ahead,
                                adaptive_buffering,
                                overlap_required_ns,
                                presentation_deadline.pre_render_abandoned(),
                                &prediction,
                                refresh_interval,
                                render_buffer_snapshot,
                            );
                            frame_pacing.log("render_begin", render_begin_fields);
                        }
                        let cpu_before = perf
                            .enabled()
                            .then(NativeProcessCpuSample::read_current)
                            .flatten();
                        let resolved_scene = resolved_scene.into_owned();

                        let _captured_scene_signature = resolved_scene.scene_identity_signature();
                        let exact_cursor_commit = cursor_render_mode
                            .is_software()
                            .then(|| server.client_cursor_render_state())
                            .flatten()
                            .map(|client_cursor| {
                                (
                                    client_cursor.surface.surface_id,
                                    client_cursor.surface.commit_sequence,
                                )
                            });
                        let surface_damage = server
                            .capture_surface_damage_presentation_for_surface_ids_and_commit(
                                resolved_scene.surface_ids(),
                                exact_cursor_commit,
                            );
                        if let Some((surface_id, _)) = exact_cursor_commit
                            && surface_damage.contains_surface_id(surface_id)
                        {
                            server.note_client_cursor_surface_sample(false);
                        }
                        let mut presentation_samples = resolved_scene
                            .surfaces
                            .iter()
                            .filter_map(|surface| {
                                server.presentation_commit_key_for_renderable_surface(surface)
                            })
                            .collect::<Vec<_>>();
                        if let Some((surface_id, commit_sequence)) = exact_cursor_commit
                            && let Some(key) = server.presentation_commit_key_for_surface_commit(
                                surface_id,
                                commit_sequence,
                            )
                        {
                            presentation_samples.push(key);
                        }
                        server.capture_frame_callbacks_for_render_with_presentation_samples(
                            presentation_samples,
                        );
                        server.set_prepared_frame_surface_damage(surface_damage);
                        let paint_outcome = match scanout.paint_server_frame(
                            frame_renderer,
                            &resolved_scene,
                            server,
                            input_state,
                            *cursor_render_mode,
                            &output_damage,
                        ) {
                            Ok(outcome) => outcome,
                            Err(error) => {
                                server.restore_prepared_frame_batch_after_render_failure();
                                server.cancel_lifecycle_precapture_after_render_failure();
                                frame_pacing.note_predictive_o1_failed();
                                frame_pacing.cancel_unsubmitted_render();
                                return Err(Box::new(error));
                            }
                        };
                        let paint_stats = paint_outcome.stats();
                        let lifecycle_snapshot = match &paint_outcome {
                            NativePaintOutcome::Rendered { lifecycle, .. } => lifecycle.clone(),
                            NativePaintOutcome::Skipped(_)
                            | NativePaintOutcome::LifecycleFallback { .. } => Default::default(),
                        };
                        render_telemetry.record_native_paint(paint_stats);
                        let render_end_ns = match monotonic_now_ns() {
                            Ok(now) => now,
                            Err(error) => {
                                scanout.finish_render_work();
                                server.restore_prepared_frame_batch_after_render_failure();
                                server.cancel_lifecycle_precapture_after_render_failure();
                                frame_pacing.note_predictive_o1_failed();
                                frame_pacing.cancel_unsubmitted_render();
                                return Err(Box::new(error));
                            }
                        };
                        frame_pacing.log(
                            "render_complete",
                            vec![
                                frame_id_field(frame_pacing.active),
                                PacingField::u64("render_generation", render_generation),
                                PacingField::u64("render_observed_at_ns", render_observed_at_ns),
                                PacingField::u64("render_end_ns", render_end_ns),
                                PacingField::u64("gpu_draw_us", paint_stats.gpu_draw_us),
                                PacingField::u64("egl_swap_us", paint_stats.egl_swap_us),
                                PacingField::u64("render_total_us", paint_stats.total_us),
                            ],
                        );
                        if matches!(paint_outcome, NativePaintOutcome::LifecycleFallback { .. }) {
                            let NativePaintOutcome::LifecycleFallback { fallbacks, .. } =
                                paint_outcome
                            else {
                                unreachable!();
                            };
                            let fallback_count = fallbacks.failed.len();
                            server.restore_prepared_frame_batch_after_render_failure();
                            for fallback in fallbacks.failed {
                                server.apply_lifecycle_render_fallback(fallback);
                            }
                            frame_pacing.note_predictive_o1_other_safe_abandonment();
                            frame_pacing.cancel_unsubmitted_render();
                            frame_scheduler.note_immediate_completion();
                            frame_completed = true;
                            *queued_redraw_requested = true;
                            *last_acquire_ready_at_ns = None;
                            drop(resolved_scene);
                            perf.log("native.lifecycle_fallback", || {
                                vec![
                                    NativePerfField::usize("fallbacks", fallback_count),
                                    NativePerfField::bool(
                                        "physical_lifecycle_ledger_changed",
                                        false,
                                    ),
                                ]
                            });
                        } else if matches!(paint_outcome, NativePaintOutcome::Skipped(_)) {
                            drop(resolved_scene);
                            if complete_compatibility_no_visual_change(
                                paint_outcome,
                                server,
                                frame_scheduler,
                                last_rendered_scene_generation,
                                scene_generation,
                                queued_redraw_requested,
                                last_client_cursor_damage,
                                last_software_cursor_damage,
                                current_client_cursor_damage,
                                current_software_cursor_damage,
                            ) {
                                frame_pacing.complete_unsubmitted_render_without_visual_change();
                                frame_completed = true;
                                perf.log("native.frame_skip", || {
                                    let mut fields = paint_stats.fields();
                                    fields.extend(output_damage.fields());
                                    fields.extend([
                                        NativePerfField::str(
                                            "reason",
                                            "renderer_no_logical_damage",
                                        ),
                                        NativePerfField::bool("egl_swap_attempted", false),
                                        NativePerfField::bool("gbm_front_buffer_locked", false),
                                        NativePerfField::bool("ready_frame_created", false),
                                        NativePerfField::u64(
                                            "render_generation",
                                            render_generation,
                                        ),
                                    ]);
                                    fields
                                });
                            }
                        } else {
                            frame_rendered = true;
                            let protocol_batch_id = server
                                .prepared_frame_batch_id()
                                .expect("rendered compatibility frame lost its protocol batch");
                            let _ = server.settle_lifecycle_precapture_for_rendered_frame(
                                protocol_batch_id,
                                &lifecycle_snapshot,
                            );
                            #[rustfmt::skip] let resolved_scene_signature = replace_ready_scene_and_signature(scene_history, &resolved_scene, lifecycle_snapshot, *frame_index, (current_client_cursor_damage, current_software_cursor_damage));
                            drop(resolved_scene);
                            server.mark_frame_callbacks_rendered(protocol_batch_id);
                            if render_ahead {
                                server.note_frame_callbacks_deferred_ready(protocol_batch_id);
                            }
                            let mut ready_fields = vec![
                                frame_id_field(frame_pacing.active),
                                PacingField::u64("render_generation", render_generation),
                            ];
                            ready_fields.extend(snapshot_fields(scanout.buffer_snapshot()));
                            frame_pacing.log("ready_queued", ready_fields);
                            let cpu_after = perf
                                .enabled()
                                .then(NativeProcessCpuSample::read_current)
                                .flatten();
                            let (cpu_user_us, cpu_system_us) = cpu_before
                                .zip(cpu_after)
                                .map(|(before, after)| after.delta_us_since(before))
                                .unwrap_or((0, 0));
                            let repaint_present_start = Instant::now();
                            #[rustfmt::skip] let (present_result, compatibility_transaction_id) = if render_ahead { (NativePresentResult::Noop, None) } else { present_composited_compatibility_frame(scanout, server, output_transactions, output_epoch.get(), target.crtc_id, presentation_deadline, *scheduled_presentation_target, scheduler_now, predicted_total_cost, pacing_mode, render_generation, effective_cursor.as_ref(), cursor_epoch, *frame_index, kms_backend, scene_history, compatibility_vrr_policy)? };
                            #[cfg(test)]
                            if !render_ahead {
                                native_io_recorder.record(NativeIoOperation::ScanoutPresent);
                            }
                            let repaint_present_us = elapsed_micros(repaint_present_start);
                            let acquire_ready_to_render_submit_us = last_acquire_ready_at_ns
                                .map(|ready_at| {
                                    monotonic_now_ns()
                                        .map(|now| now.saturating_sub(ready_at) / 1_000)
                                })
                                .transpose()?
                                .unwrap_or(0);
                            match present_result {
                                NativePresentResult::AsyncSubmitted {
                                    token,
                                    framebuffer_id,
                                    transaction_id,
                                } => {
                                    scene_history.queue_submission_or_error(token)?;
                                    #[rustfmt::skip] record_compatibility_scene_identity(presentation_trace, scanout, transaction_id, *frame_index, render_generation, resolved_scene_signature)?;
                                    server.mark_prepared_frame_submitted();
                                    #[cfg(test)]
                                    native_io_recorder.record(NativeIoOperation::PageflipSubmit);
                                    #[cfg(test)]
                                    native_io_recorder.record(match kms_backend.effective_kind() {
                                        oblivion_one::native::kms::KmsBackendKind::Atomic => {
                                            NativeIoOperation::AtomicCommit
                                        }
                                        oblivion_one::native::kms::KmsBackendKind::Legacy => {
                                            NativeIoOperation::LegacyCommit
                                        }
                                    });
                                    let atomic_primary_registered = register_primary_transaction(
                                        atomic_commit_arbiter,
                                        server,
                                        kms_backend.effective_kind(),
                                        token,
                                        output_epoch.get(),
                                        target.crtc_id,
                                        transaction_id,
                                        *frame_index,
                                        framebuffer_id,
                                        monotonic_now_ns()?,
                                        output_transactions,
                                        presentation_trace,
                                    )?;
                                    if let Some(cursor) = atomic_cursor.as_mut()
                                        && atomic_primary_registered
                                        && cursor.needs_submission_for(effective_cursor.as_ref())
                                        && let Some(cursor_token) = PageFlipToken::new(token)
                                    {
                                        let state = effective_cursor.clone().unwrap_or_else(|| {
                                            let mut hidden = cursor.desired().clone();
                                            hidden.visible = false;
                                            hidden.framebuffer_id = None;
                                            hidden
                                        });
                                        cursor.begin_primary_submission(cursor_token, state);
                                    }
                                    frame_scheduler
                                        .note_async_submission(token, monotonic_now_ns()?)
                                        .map_err(io::Error::other)?;
                                    if atomic_primary_registered {
                                        frame_scheduler
                                            .defer_page_flip_watchdog_to_atomic_arbiter();
                                    }
                                    frame_pacing.note_submit(
                                        token,
                                        monotonic_now_ns()?,
                                        false,
                                        pacing_mode,
                                    );
                                    server.complete_frame_callbacks_after_admission(
                                        protocol_batch_id,
                                        FrameCallbackAdmission::Immediate,
                                    );
                                    frame_submitted = true;
                                }
                                NativePresentResult::Immediate => {
                                    if !promote_immediate_and_publish(scene_history, server) {
                                        return Err(io::Error::other(
                                            "immediate compatibility presentation has no rendered scene snapshot",
                                        )
                                        .into());
                                    }
                                    let transaction_id = record_immediate_scene_identity(
                                        presentation_trace,
                                        compatibility_transaction_id,
                                        *frame_index,
                                        render_generation,
                                        resolved_scene_signature,
                                    )?;
                                    frame_scheduler.note_immediate_completion();
                                    let finish_frame_start = Instant::now();
                                    complete_immediate_output_transaction(
                                        output_transactions,
                                        presentation_trace,
                                        server,
                                        transaction_id,
                                        MonotonicTimestampNs::new(monotonic_now_ns()?),
                                    )?;
                                    frame_completed = true;
                                    perf.log("native.finish_frame", || {
                                        vec![
                                            NativePerfField::str("reason", "immediate_scanout"),
                                            NativePerfField::u64(
                                                "elapsed_us",
                                                elapsed_micros(finish_frame_start),
                                            ),
                                            NativePerfField::usize(
                                                "surfaces",
                                                server.renderable_surfaces().len(),
                                            ),
                                            NativePerfField::u64(
                                                "render_generation",
                                                server.render_generation(),
                                            ),
                                        ]
                                    });
                                }
                                NativePresentResult::Noop => {
                                    debug_assert!(compatibility_transaction_id.is_none());
                                    if render_ahead {
                                        frame_scheduler.note_render_ahead_ready();
                                        frame_pacing.note_render_ahead_ready(monotonic_now_ns()?);
                                    } else {
                                        return Err(io::Error::other(
                                    "native scanout rendered a frame but did not submit or complete it",
                                )
                                .into());
                                    }
                                }
                            }
                            if !render_ahead {
                                *last_client_cursor_damage = current_client_cursor_damage;
                                *last_software_cursor_damage = current_software_cursor_damage;
                            }
                            *last_acquire_ready_at_ns = None;
                            if !render_ahead {
                                *frame_index = frame_index.saturating_add(1);
                            }
                            log_native_frame(
                                perf,
                                &paint_stats,
                                &output_damage,
                                *frame_index,
                                render_ahead,
                                mode_label,
                                *cursor_render_mode,
                                output_refresh_rate.rounded_hz(),
                                server.renderable_surfaces().len(),
                                render_generation,
                                scene_changed,
                                render_cause,
                                tick_us,
                                pageflip_pending_at_tick,
                                input_drain_us,
                                raw_input_events,
                                coalesced_input_events,
                                pageflip_drain_us,
                                pageflip_completed,
                                cycle.present_us,
                                repaint_present_us,
                                scanout.ready_frame_queued(),
                                acquire_ready_to_render_submit_us,
                                cpu_user_us,
                                cpu_system_us,
                                pending_frame_work,
                                redraw_requested,
                                skipped_input_repaints,
                                accepted,
                            );
                            *queued_redraw_requested = false;
                            *last_rendered_scene_generation = scene_generation;
                            *last_submitted_cursor_epoch = cursor_epoch;
                            cursor_output_arbitration.consume(cursor_epoch);
                        }
                    }
                }
            }
        } else if scheduler_decision == SchedulerDecision::CompleteProtocolOnly {
            complete_protocol_only_tick(
                server,
                frame_scheduler,
                perf,
                ProtocolCycleMetrics::from_cycle(
                    cycle,
                    render_generation,
                    effective_render_target_available,
                    scene_changed,
                    pending_frame_work,
                    redraw_requested,
                ),
            );
            frame_completed = true;
        } else if matches!(
            scheduler_decision,
            SchedulerDecision::WaitForPageFlip | SchedulerDecision::WaitForBuffer
        ) {
            log_wait_for_presentation(
                frame_pacing,
                scanout,
                perf,
                scheduler_decision,
                ProtocolCycleMetrics::from_cycle(
                    cycle,
                    render_generation,
                    effective_render_target_available,
                    scene_changed,
                    pending_frame_work,
                    redraw_requested,
                ),
            )?;
        } else if skipped_input_repaints > 0 {
            log_no_visual_work(
                perf,
                ProtocolCycleMetrics::from_cycle(
                    cycle,
                    render_generation,
                    effective_render_target_available,
                    scene_changed,
                    pending_frame_work,
                    redraw_requested,
                ),
            );
        }
        cycle.record_presentation_result(frame_completed, frame_rendered, frame_submitted);
        self.update_cycle_metrics(cycle, scheduler_decision)?;
        super::busy_loop::note_cycle_exit(line!());
        Ok(())
    }
}

/// Guarded variable overlap policy, enabled by default.
fn vrr_overlap_enabled() -> bool {
    oblivion_one::native::vrr_window::experimental_render_overlap_enabled()
}

pub(super) fn vrr_cursor_piggyback_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("OBLIVION_ONE_VRR_CURSOR_PIGGYBACK").map_or(true, |value| value != "off")
    })
}

pub(super) fn cursor_position_only(
    current: &AtomicCursorVisualState,
    desired: &AtomicCursorVisualState,
) -> bool {
    current.visible
        && desired.visible
        && (current.x != desired.x || current.y != desired.y)
        && AtomicCursorVisualState {
            x: desired.x,
            y: desired.y,
            ..*current
        } == *desired
}

fn phase1_reactive_pacing_candidate(adaptive_sync_candidate: bool, async_candidate: bool) -> bool {
    adaptive_sync_candidate || async_candidate
}

fn phase1_desired_primary_credit(reactive_candidate: bool, requested_credit: u8) -> u8 {
    if reactive_candidate {
        1
    } else {
        requested_credit
    }
}

#[cfg(test)]
mod phase1_presentation_pacing_tests {
    use super::*;

    #[test]
    fn vrr_cursor_coalescing_only_delays_position_changes() {
        let current = AtomicCursorVisualState {
            visible: true,
            framebuffer_id: Some(1),
            ..AtomicCursorVisualState::hidden(32, 32)
        };
        let moved = AtomicCursorVisualState { x: 42, ..current };
        assert!(cursor_position_only(&current, &moved));
        assert!(!cursor_position_only(&current, &current));
        assert!(!cursor_position_only(
            &current,
            &AtomicCursorVisualState {
                visible: false,
                ..moved
            }
        ));
        assert!(!cursor_position_only(
            &current,
            &AtomicCursorVisualState {
                image_generation: 2,
                ..moved
            }
        ));
        assert!(!cursor_position_only(
            &current,
            &AtomicCursorVisualState {
                hotspot_x: 2,
                ..moved
            }
        ));
    }

    #[test]
    fn every_non_vsync_candidate_disables_render_ahead_in_phase_one() {
        for (adaptive_sync, async_mode, expected_reactive) in [
            (false, false, false),
            (true, false, true),
            (false, true, true),
            (true, true, true),
        ] {
            let reactive = phase1_reactive_pacing_candidate(adaptive_sync, async_mode);
            assert_eq!(reactive, expected_reactive);
            let desired_credit = phase1_desired_primary_credit(reactive, 3);
            assert_eq!(desired_credit, if expected_reactive { 1 } else { 3 });
            assert_eq!(desired_credit > 1, !expected_reactive);
        }
    }
}

/// Logs `native.fullscreen_plan` whenever the plan inputs change, so a trace
/// names the condition behind each VRR/tearing eligibility flip.
fn log_fullscreen_plan_change(server: &OwnCompositorServer) {
    let perf = NativePerfLogger::from_env();
    if !perf.enabled_for("native.fullscreen_plan") {
        return;
    }
    thread_local! {
        static LAST: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }
    let detail = server.fullscreen_plan_diagnostic();
    let changed = LAST.with(|last| {
        let mut last = last.borrow_mut();
        if *last == detail {
            false
        } else {
            last.clone_from(&detail);
            true
        }
    });
    if changed {
        perf.log("native.fullscreen_plan", || {
            vec![
                NativePerfField::u64("at_ns", monotonic_now_ns().unwrap_or_default()),
                NativePerfField::str("detail", detail),
            ]
        });
    }
}


// Default on for the local deployment; explicit 0 disables speculation.
// Deadline, ownership, cache capacity and acquire-fence gates are unchanged.
fn pending_direct_preparation_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_DIRECT_PENDING_PREPARE").is_none_or(|v| v == "1")
    })
}
