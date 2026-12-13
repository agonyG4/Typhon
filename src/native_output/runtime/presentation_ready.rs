use super::presentation_cursor::freeze_primary_cursor_presentation;
use super::presentation_transactions::{
    complete_immediate_output_transaction, present_compatibility_frame,
    register_primary_transaction,
};
use super::presentation_worker::{
    promote_immediate_and_publish, queue_compatibility_for_presentation,
    submit_explicit_ready_for_presentation, validation_base_for_submission, worker_ctx,
};
use super::*;
use crate::native_output::kms_worker::KmsCommitWorkerHandle;
#[cfg(test)]
use crate::native_output::presentation::kms_timing::KmsPresentationTiming;
use oblivion_one::compositor::FrameCallbackAdmission;
#[cfg(test)]
use oblivion_one::native::kms::KmsBackendKind;
use oblivion_one::native::presentation_deadline::{
    MonotonicTimestampNs, PresentationDeadlinePlanner, ReadyPresentationServiceEstimate,
};

#[derive(Debug, Eq, PartialEq)]
pub(super) enum ReadyPullInResult {
    PulledIn,
    RejectedTooLate,
    RejectedOwned,
    RejectedIdentity,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pull_ready_frame_into_reachable_opportunity(
    explicit: &mut AtomicEglGbmScanout,
    output_transactions: &mut OutputTransactionLedger,
    presentation_deadline: &PresentationDeadlinePlanner,
    presentation_timing: &KmsPresentationTimingModel,
    frame_pacing: &mut NativeFramePacing,
    frame_scheduler: &mut NativeFrameScheduler,
    now: MonotonicTimestampNs,
    output_generation: u64,
    dispatch_budget_ns: u64,
) -> NativeResult<ReadyPullInResult> {
    pull_ready_frame_into_reachable_opportunity_on_swapchain(
        explicit.swapchain_mut()?,
        output_transactions,
        presentation_deadline,
        presentation_timing,
        frame_pacing,
        frame_scheduler,
        now,
        output_generation,
        dispatch_budget_ns,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pull_ready_frame_into_reachable_opportunity_on_swapchain(
    swapchain: &mut AtomicOutputSwapchain,
    output_transactions: &mut OutputTransactionLedger,
    presentation_deadline: &PresentationDeadlinePlanner,
    presentation_timing: &KmsPresentationTimingModel,
    frame_pacing: &mut NativeFramePacing,
    frame_scheduler: &mut NativeFrameScheduler,
    now: MonotonicTimestampNs,
    output_generation: u64,
    dispatch_budget_ns: u64,
) -> NativeResult<ReadyPullInResult> {
    frame_pacing.note_ready_pull_in_attempt();
    if frame_pacing.ready_predictive_attempt_id().is_some()
        || frame_pacing.ready_worker_submission_reserved()
    {
        return Ok(ReadyPullInResult::RejectedIdentity);
    }

    let Some(ready_identity) = swapchain.ready_identity() else {
        return Ok(ReadyPullInResult::RejectedIdentity);
    };
    let current_target = match ready_identity.reservation {
        crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(
            target,
        ) => target,
        crate::native_output::presentation::transaction::FramePresentationReservation::Variable(
            _,
        )
        | crate::native_output::presentation::transaction::FramePresentationReservation::DeferredO1(
            _,
        ) | crate::native_output::presentation::transaction::FramePresentationReservation::DeferredVrr(_) => return Ok(ReadyPullInResult::RejectedIdentity),
    };
    if !current_target.is_binding() {
        return Ok(ReadyPullInResult::RejectedIdentity);
    }
    let Some(record) = output_transactions.transaction(ready_identity.transaction_id) else {
        return Ok(ReadyPullInResult::RejectedIdentity);
    };
    if record.descriptor().output_generation() != output_generation {
        return Ok(ReadyPullInResult::RejectedIdentity);
    }

    let Some(mut frontier) = swapchain.last_presented_primary_claim() else {
        return Ok(ReadyPullInResult::RejectedIdentity);
    };
    if let Some(future) = swapchain.latest_future_fixed_target()? {
        let future_claim = future.physical_claim();
        if future_claim.sequence <= frontier.sequence
            || future_claim.presentation_time <= frontier.presentation_time
        {
            return Ok(ReadyPullInResult::RejectedIdentity);
        }
        frontier = future_claim;
    }

    let remaining_service = ReadyPresentationServiceEstimate::new(
        dispatch_budget_ns,
        presentation_timing.apply_guard_ns(),
    );
    let Some(pull_in) = presentation_deadline.ready_target_pull_in(
        now,
        remaining_service,
        frontier,
        current_target,
    ) else {
        return Ok(ReadyPullInResult::RejectedTooLate);
    };
    let old_target = pull_in.abandoned_target();
    let new_target = pull_in.replacement_target();
    let submit_window = match presentation_timing.submit_window(
        new_target.presentation_time.get(),
        now.get(),
        dispatch_budget_ns,
    ) {
        Ok(window) => window,
        Err(_) => return Ok(ReadyPullInResult::RejectedTooLate),
    };

    let mut replacement_identity = ready_identity;
    replacement_identity.reservation =
        crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(
            new_target,
        );
    let transaction_replacement = match output_transactions.prepare_ready_target_replacement(
        ready_identity.transaction_id,
        old_target,
        new_target,
    ) {
        Ok(prepared) => prepared,
        Err(_) => return Ok(ReadyPullInResult::RejectedIdentity),
    };
    let swapchain_replacement = match swapchain.prepare_ready_target_replacement(
        ready_identity,
        old_target,
        new_target,
        submit_window,
    ) {
        Ok(prepared) => prepared,
        Err(_) => return Ok(ReadyPullInResult::RejectedOwned),
    };
    let pacing_replacement = match frame_pacing
        .prepare_fixed_target_physical_metadata_rebase(ready_identity, replacement_identity)
    {
        Ok(prepared) => prepared,
        Err(_) => return Ok(ReadyPullInResult::RejectedIdentity),
    };
    let scheduler_replacement = if frame_scheduler.ready_frame_queued() {
        match frame_scheduler
            .prepare_ready_target_metadata_rebase(Some(old_target), Some(new_target))
        {
            Ok(prepared) => Some(prepared),
            Err(_) => return Ok(ReadyPullInResult::RejectedIdentity),
        }
    } else {
        if frame_scheduler.ready_target().is_some() {
            return Ok(ReadyPullInResult::RejectedIdentity);
        }
        None
    };

    output_transactions.commit_prepared_ready_target_replacement(transaction_replacement);
    swapchain.commit_prepared_ready_target_replacement(swapchain_replacement);
    frame_pacing.commit_fixed_target_physical_metadata_rebase(pacing_replacement);
    if let Some(scheduler_replacement) = scheduler_replacement {
        frame_scheduler.commit_ready_target_metadata_rebase(scheduler_replacement);
    }
    frame_pacing.note_ready_pull_in_success(old_target, new_target);
    Ok(ReadyPullInResult::PulledIn)
}

/// Once KMS owns a variable primary, its timing FD is observation-only.
/// Keep the FD on the frame for pageflip sampling, but do not register it
/// with the reactor. Fixed pacing still needs early deadline evidence.
pub(super) fn pending_timing_wake_required(
    reservation: crate::native_output::presentation::transaction::FramePresentationReservation,
) -> bool {
    reservation.variable().is_none()
}

pub(super) fn pending_timing_wake_fd(explicit: &AtomicEglGbmScanout) -> Option<std::os::fd::RawFd> {
    let pending = explicit.swapchain().ok()?.pending_identity()?;
    if pending_timing_wake_required(pending.frame.reservation) {
        explicit.pending_timing_fd()
    } else {
        None
    }
}

pub(super) fn ensure_async_render_fence_ready(
    explicit: &AtomicEglGbmScanout,
    output_transactions: &OutputTransactionLedger,
    transaction_id: OutputTransactionId,
    output_render_fence_token: &mut Option<ReactorToken>,
    event_loop: &mut NativeEventLoop,
) -> NativeResult<bool> {
    let is_async = output_transactions
        .transaction(transaction_id)
        .is_some_and(|transaction| transaction.descriptor().presentation_mode().is_async());
    if !is_async || explicit.ready_render_fence_is_signaled()? {
        return Ok(true);
    }
    if output_render_fence_token.is_none()
        && let Some(fd) = explicit.ready_render_fence_fd()
    {
        *output_render_fence_token =
            Some(event_loop.register(fd, NativeEventSource::OutputRenderFence)?);
    }
    Ok(false)
}

/// A receipt-time recovery claim is not sufficient evidence to bind overlap.
pub(super) fn vrr_overlap_predecessor_qualified(
    swapchain: &crate::native_output::scanout::AtomicOutputSwapchain,
    recorder: &super::vrr_cadence::VrrCadenceRecorder,
) -> bool {
    swapchain
        .last_presented_primary_claim()
        .is_some_and(|claim| recorder.has_recorded_physical_anchor(claim.presentation_time.get()))
}

/// Shared last-mile policy for overlap binding and admission. Ordinary
/// reactive VRR reservations retain their existing submission semantics.
pub(super) fn vrr_overlap_rejection(
    explicit: &AtomicEglGbmScanout,
    output_transactions: &OutputTransactionLedger,
    owner: crate::native_output::scanout::OutputFrameIdentitySnapshot,
    server: &OwnCompositorServer,
    confirmed: ConfirmedKmsPresentationState,
    output_generation: u64,
    policy: VrrPolicy,
    desktop_unstable: bool,
) -> Option<&'static str> {
    if confirmed.mode != OutputPresentationMode::AdaptiveSync
        || !confirmed.vrr_request_confirmed_for(output_generation)
    {
        return Some("confirmed_state_changed");
    }
    if explicit.vrr_generation_rejected(output_generation) {
        return Some("generation_rejected");
    }
    let (policy, vrr_owner) = server.vrr_scene_policy(policy, server.fullscreen_render_plan_metrics());
    if policy
        .cadence_blocker(vrr_owner.is_some(), desktop_unstable)
        .is_some()
    {
        return Some("policy_or_scene_changed");
    }
    let overlap_context = match owner.reservation {
        FramePresentationReservation::DeferredVrr(intent) => intent.context(),
        FramePresentationReservation::Variable(reservation) => reservation.overlap_context(),
        _ => None,
    };
    if vrr_owner.is_none() {
        return Some("cadence_owner_lost");
    }
    if let Some(context) = overlap_context {
        let Some(now) = monotonic_now_ns().ok().map(MonotonicTimestampNs::new) else {
            return Some("clock_unavailable");
        };
        if !context.still_eligible(vrr_owner, now) || !context.generation_matches(server.vrr_owner_generation(output_transactions.output_id())) {
            return Some("cadence_owner_changed_or_expired");
        }
    }
    if server.has_pending_interactive_visual_work() || server.workspace_presentation_active() {
        return Some("interactive_work");
    }
    if server.has_active_commit_timing_ownership()
        || server.frame_batch_has_commit_timing_claims(owner.protocol_batch_id)
    {
        return Some("commit_timing");
    }
    if oblivion_one::compositor::TearingPolicy::configured().allows_async_request()
        && server
            .fullscreen_tree_presentation_metadata()
            .is_some_and(|metadata| metadata.hint.is_async())
    {
        return Some("async_request");
    }
    if !output_transactions
        .transaction(owner.transaction_id)
        .is_some_and(|record| {
            record.descriptor().presentation_state_key() == confirmed.presentation_state_key()
                && record
                    .descriptor()
                    .presentation_validation_key()
                    .is_some_and(|key| explicit.presentation_validation_is_accepted(key))
        })
    {
        return Some("qualification_changed");
    }
    None
}

pub(super) enum ReadySubmissionResult {
    Submitted,
    Unavailable,
    AdmissionDeferred,
    VariableRetryRequired,
    SplitRetryRequired,
    PolicyRetryRequired,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn submit_ready_frame(
    scheduler_decision: SchedulerDecision,
    worker_mode: bool,
    worker: Option<&KmsCommitWorkerHandle>,
    server: &mut OwnCompositorServer,
    kms_backend: &KmsBackendSelection,
    scanout: &mut NativeScanoutBackend,
    crtc_id: u32,
    output_generation: u64,
    mode_label: &str,
    refresh_hz: u32,
    compatibility_target: Option<PresentationTarget>,
    compatibility_submit_window: Option<KmsSubmitWindow>,
    render_generation: u64,
    cursor: Option<&AtomicCursorVisualState>,
    cursor_epoch: u64,
    cursor_render_mode: NativeCursorRenderMode,
    cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    atomic_cursor: &mut Option<NativeAtomicCursor>,
    cursor_output_arbitration: &mut NativeCursorOutputArbitration,
    last_submitted_cursor_epoch: &mut u64,
    frame_scheduler: &mut NativeFrameScheduler,
    frame_pacing: &mut NativeFramePacing,
    output_render_fence_token: &mut Option<ReactorToken>,
    event_loop: &mut NativeEventLoop,
    atomic_commit_arbiter: &mut AtomicCommitArbiter,
    output_transactions: &mut OutputTransactionLedger,
    presentation_trace: &mut PresentationTransactionTraceRing,
    cursor_reveal_trace: &mut Option<CursorRevealTraceLedger>,
    pacing_mode: NativeOutputPacingMode,
    presented_planes: crate::native_output::presentation::plane::PresentedPlaneSnapshot,
    scene_history: &mut NativeSceneHistory,
    frame_index: &mut u64,
    frame_submitted: &mut bool,
    perf: NativePerfLogger,
    vrr_policy: VrrPolicy,
    #[cfg(test)] native_io_recorder: &mut NativeIoRecorder,
) -> NativeResult<ReadySubmissionResult> {
    let repaint_present_start = Instant::now();
    let explicit_submission = matches!(scanout, NativeScanoutBackend::AtomicEglGbm(_));
    let guard = if let NativeScanoutBackend::AtomicEglGbm(explicit) = scanout {
        explicit.swapchain()?.ready_identity().and_then(|identity| {
            match identity.reservation {
                crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(
                    target,
                ) => Some((identity.protocol_batch_id, Some(target))),
                crate::native_output::presentation::transaction::FramePresentationReservation::Variable(
                    _,
                ) => Some((identity.protocol_batch_id, None)),
                crate::native_output::presentation::transaction::FramePresentationReservation::DeferredO1(_) | crate::native_output::presentation::transaction::FramePresentationReservation::DeferredVrr(_) => None,
            }
        })
    } else {
        server
            .prepared_frame_batch_id()
            .zip(compatibility_target.map(Some))
    };
    let callback_batch_id = guard.map(|(batch_id, _)| batch_id);
    let Some(validation_base) = validation_base_for_submission(
        worker,
        output_transactions.output_id(),
        presented_planes,
        output_generation,
        crtc_id,
    ) else {
        if let Some(batch_id) = callback_batch_id {
            server.note_frame_callback_admission_failure(batch_id);
        }
        return Ok(ReadySubmissionResult::Unavailable);
    };
    let primary_cursor_presentation = freeze_primary_cursor_presentation(
        presented_planes.cursor.delivery,
        cursor_delivery,
        cursor,
        atomic_cursor.as_ref(),
        cursor_epoch,
        match cursor_render_mode {
            NativeCursorRenderMode::SoftwareClient => Some(crate::native_output::presentation::plane::CursorSource::Client),
            NativeCursorRenderMode::Software => Some(crate::native_output::presentation::plane::CursorSource::Theme),
            NativeCursorRenderMode::Hardware => None,
        },
    );
    if let Some((batch_id, guard_target)) = guard {
        let commit_timing_safe = match guard_target {
            Some(target) => server.commit_timing_submission_is_safe_for_batch(
                batch_id,
                target.presentation_time,
                target.clock_generation,
            ),
            None => !server.frame_batch_has_commit_timing_claims(batch_id),
        };
        if !commit_timing_safe {
            server.note_frame_callback_admission_failure(batch_id);
            return Ok(ReadySubmissionResult::Unavailable);
        }
    }
    let (present_result, compatibility_transaction_id) =
        if let NativeScanoutBackend::AtomicEglGbm(explicit) = scanout {
            let transaction_id = explicit
                .swapchain()?
                .ready_transaction_id()
                .ok_or_else(|| io::Error::other("ready explicit frame has no transaction ID"))?;
            super::presentation_transactions::trace_cursor_epoch_transaction(
                output_transactions,
                presentation_trace,
                transaction_id,
            );
            let presentation_mode = output_transactions
                .transaction(transaction_id)
                .ok_or_else(|| {
                    io::Error::other("ready transaction disappeared before fence check")
                })?
                .descriptor()
                .presentation_mode();
            if presentation_mode.is_async()
                && !ensure_async_render_fence_ready(
                    explicit,
                    output_transactions,
                    transaction_id,
                    output_render_fence_token,
                    event_loop,
                )?
            {
                if let Some(batch_id) = callback_batch_id {
                    server.note_frame_callback_admission_failure(batch_id);
                }
                return Ok(ReadySubmissionResult::Unavailable);
            }
            let explicit_outcome = submit_explicit_ready_for_presentation(
                worker_mode,
                worker,
                explicit,
                kms_backend,
                server,
                output_transactions,
                atomic_commit_arbiter,
                presentation_trace,
                transaction_id,
                output_generation,
                crtc_id,
                worker_ctx(
                    atomic_cursor.as_ref(),
                    frame_pacing,
                    frame_scheduler,
                    scene_history,
                    &perf,
                    validation_base,
                    cursor_delivery,
                    primary_cursor_presentation,
                ),
                true,
                cursor_reveal_trace,
                vrr_policy,
            )?;
            let (token, framebuffer_id, transaction_id) = match explicit_outcome {
                super::presentation_worker::ExplicitReadySubmissionOutcome::Submitted {
                    token,
                    framebuffer_id,
                    transaction_id,
                    transport: _,
                } => (token, framebuffer_id, transaction_id),
                super::presentation_worker::ExplicitReadySubmissionOutcome::AdmissionDeferred {
                    reason: _,
                } => return Ok(ReadySubmissionResult::AdmissionDeferred),
                super::presentation_worker::ExplicitReadySubmissionOutcome::VariableRetryRequired {
                    owner: _,
                    rejection: _,
                } => {
                    super::cycle::recover_or_arm_suspended_output_ownership(
                        explicit,
                        event_loop,
                        output_render_fence_token,
                    )?;
                    return Ok(ReadySubmissionResult::VariableRetryRequired);
                }
                super::presentation_worker::ExplicitReadySubmissionOutcome::PolicyRetryRequired => {
                    super::cycle::recover_or_arm_suspended_output_ownership(
                        explicit, event_loop, output_render_fence_token,
                    )?;
                    return Ok(ReadySubmissionResult::PolicyRetryRequired);
                }
                super::presentation_worker::ExplicitReadySubmissionOutcome::SplitRetryRequired => {
                    super::cycle::recover_or_arm_suspended_output_ownership(
                        explicit, event_loop, output_render_fence_token,
                    )?;
                    return Ok(ReadySubmissionResult::SplitRetryRequired);
                }
            };
            // The explicit Atomic path owns the KMS presentation token. Move
            // the exact rendered scene from ready to submitted only after the
            // backend has accepted that token; pageflip-time transition
            // preparation is keyed by this same token.
            scene_history.queue_submission_or_error(token)?;
            server.trace_surface_pipeline_active_surfaces(
                oblivion_one::compositor::SurfacePipelineEvent::OutputFrameSubmitted,
                callback_batch_id.map(|batch_id| batch_id.get()),
                Some(transaction_id.get()),
                scene_history.submitted_frame_id(token),
                Some(token),
            );
            explicit.mark_composited_submission();
            (
                NativePresentResult::AsyncSubmitted {
                    token,
                    framebuffer_id,
                    transaction_id: Some(transaction_id),
                },
                None,
            )
        } else if worker_mode
            && matches!(
                scanout,
                NativeScanoutBackend::NativeEglGbm(_) | NativeScanoutBackend::Gbm(_)
            )
        {
            let compatibility_target = compatibility_target
                .ok_or_else(|| io::Error::other("compatibility worker submission has no target"))?;
            let cursor_pin = match (atomic_cursor.as_ref(), cursor) {
                (Some(native_cursor), Some(state)) if state.framebuffer_id.is_some() => {
                    Some(native_cursor.pin_framebuffer_for(state)?)
                }
                _ => None,
            };
            let pacing_ticket = frame_pacing
                .reserve_worker_submission(true)
                .map_err(io::Error::other)?;
            let test_only = atomic_cursor.as_ref().map_or(
                crate::native_output::kms_worker::KmsTestOnlyPolicy::Skip,
                |cursor| match cursor.scheduled_test_policy() {
                    KmsCursorTestPolicy::Required => {
                        crate::native_output::kms_worker::KmsTestOnlyPolicy::Required
                    }
                    KmsCursorTestPolicy::NotApplicable | KmsCursorTestPolicy::SkipProven => {
                        crate::native_output::kms_worker::KmsTestOnlyPolicy::Skip
                    }
                },
            );
            let Some(compatibility_submit_window) = compatibility_submit_window else {
                if let Some(batch_id) = callback_batch_id {
                    server.note_frame_callback_admission_failure(batch_id);
                }
                if pacing_ticket.is_some() && !frame_pacing.cancel_worker_submission(pacing_ticket)
                {
                    return Err(io::Error::other(
                        "missing compatibility submit window left worker pacing reservation",
                    )
                    .into());
                }
                return Ok(ReadySubmissionResult::Unavailable);
            };
            let result = match queue_compatibility_for_presentation(
                worker.ok_or_else(|| io::Error::other("worker transport has no worker"))?,
                scanout,
                kms_backend,
                server,
                output_transactions,
                atomic_commit_arbiter,
                presentation_trace,
                output_generation,
                crtc_id,
                compatibility_target,
                compatibility_submit_window,
                pacing_mode,
                render_generation,
                cursor,
                atomic_cursor
                    .as_ref()
                    .map(super::presentation_cursor::cursor_source_for_trace),
                atomic_cursor
                    .as_ref()
                    .and_then(|cursor_state| cursor.map(|_| cursor_state.desired_revision())),
                cursor_delivery,
                primary_cursor_presentation,
                cursor_pin,
                atomic_cursor.as_ref().and_then(|native_cursor| {
                    cursor.and_then(|state| native_cursor.capability_key_for(state))
                }),
                pacing_ticket,
                crate::native_output::kms_worker::KmsCommitTestPolicy::from_cursor(test_only),
                cursor_epoch,
                validation_base,
                vrr_policy,
            ) {
                Ok(result) => result,
                Err(error) => {
                    scene_history.discard_ready();
                    if pacing_ticket.is_some()
                        && !frame_pacing.cancel_worker_submission(pacing_ticket)
                    {
                        return Err(io::Error::other(
                            "failed compatibility worker pacing identity mismatch",
                        )
                        .into());
                    }
                    return Err(error);
                }
            };
            let Some(result) = result else {
                if let Some(batch_id) = callback_batch_id {
                    server.note_frame_callback_admission_failure(batch_id);
                }
                if pacing_ticket.is_some() && !frame_pacing.cancel_worker_submission(pacing_ticket)
                {
                    return Err(io::Error::other(
                        "unavailable compatibility worker pacing identity mismatch",
                    )
                    .into());
                }
                return Ok(ReadySubmissionResult::Unavailable);
            };
            result
        } else {
            let compatibility_target = compatibility_target.ok_or_else(|| {
                io::Error::other("compatibility pageflip started without a target")
            })?;
            let result = present_compatibility_frame(
                scanout,
                server,
                output_transactions,
                output_generation,
                crtc_id,
                compatibility_target,
                pacing_mode,
                render_generation,
                cursor,
                cursor_epoch,
                *frame_index,
                Some(kms_backend),
                |scanout, presentation_mode, content_type| {
                    scanout.present(kms_backend, cursor, presentation_mode, content_type)
                },
                vrr_policy,
            );
            match result {
                Ok(result) => result,
                Err(error) => {
                    scene_history.discard_ready();
                    return Err(error);
                }
            }
        };
    #[cfg(test)]
    native_io_recorder.record(NativeIoOperation::ScanoutPresent);
    let repaint_present_us = elapsed_micros(repaint_present_start);
    match present_result {
        NativePresentResult::AsyncSubmitted {
            token,
            framebuffer_id,
            transaction_id,
        } => {
            if !explicit_submission && !scene_history.queue_submission(token) {
                scene_history.discard_ready();
                return Err(io::Error::other(
                    "compatibility submission has no rendered scene snapshot",
                )
                .into());
            }
            let atomic_primary_registered = if worker_mode {
                true
            } else {
                register_primary_transaction(
                    atomic_commit_arbiter,
                    server,
                    kms_backend.effective_kind(),
                    token,
                    output_generation,
                    crtc_id,
                    transaction_id,
                    *frame_index,
                    framebuffer_id,
                    monotonic_now_ns()?,
                    output_transactions,
                    presentation_trace,
                )?
            };
            if !worker_mode
                && let Some(cursor_state) = atomic_cursor.as_mut()
                && cursor_state.needs_submission_for(cursor)
                && let Some(cursor_token) = PageFlipToken::new(token)
            {
                let state = cursor.cloned().unwrap_or_else(|| {
                    let mut hidden = cursor_state.desired().clone();
                    hidden.visible = false;
                    hidden.framebuffer_id = None;
                    hidden
                });
                cursor_state.begin_primary_submission(cursor_token, state);
            }
            if !worker_mode {
                *last_submitted_cursor_epoch = cursor_epoch;
                cursor_output_arbitration.consume(cursor_epoch);
            }
            if !explicit_submission {
                server.mark_prepared_frame_submitted();
            }
            #[cfg(test)]
            native_io_recorder.record(NativeIoOperation::PageflipSubmit);
            #[cfg(test)]
            native_io_recorder.record(match kms_backend.effective_kind() {
                KmsBackendKind::Atomic => NativeIoOperation::AtomicCommit,
                KmsBackendKind::Legacy => NativeIoOperation::LegacyCommit,
            });
            if worker_mode && !explicit_submission {
                let transaction_id = transaction_id.ok_or_else(|| {
                    io::Error::other("worker Atomic submission has no transaction ID")
                })?;
                frame_scheduler
                    .reserve_worker_submission(token, transaction_id.get())
                    .map_err(io::Error::other)?;
            } else if !worker_mode && !explicit_submission {
                frame_scheduler
                    .note_ready_submission(token, monotonic_now_ns()?)
                    .map_err(io::Error::other)?;
                if atomic_primary_registered {
                    frame_scheduler.defer_page_flip_watchdog_to_atomic_arbiter();
                }
            }
            if explicit_submission {
                frame_scheduler.consume_ready_frame();
            }
            if let Some(batch_id) = callback_batch_id {
                server.complete_frame_callbacks_after_admission(
                    batch_id,
                    FrameCallbackAdmission::Ready,
                );
            }
            if !worker_mode {
                frame_pacing.note_submit(token, monotonic_now_ns()?, true, pacing_mode);
            }
            if explicit_submission
                && !worker_mode
                && output_render_fence_token.is_none()
                && let NativeScanoutBackend::AtomicEglGbm(explicit) = &*scanout
                && let Some(fd) = pending_timing_wake_fd(explicit)
            {
                *output_render_fence_token =
                    Some(event_loop.register(fd, NativeEventSource::OutputRenderFence)?);
            }
            *frame_submitted = true;
            *frame_index = frame_index.saturating_add(1);
            perf.log("native.frame", || {
                vec![
                    NativePerfField::u64("index", *frame_index),
                    NativePerfField::str("phase", "ready-submit"),
                    NativePerfField::str("mode", mode_label.to_owned()),
                    NativePerfField::str("cursor", cursor_render_mode.as_str()),
                    NativePerfField::u64("refresh_hz", u64::from(refresh_hz)),
                    NativePerfField::u64("repaint_present_us", repaint_present_us),
                    NativePerfField::u64("pageflip_token", token),
                    NativePerfField::bool(
                        "render_ahead_ready",
                        scheduler_decision == SchedulerDecision::SubmitReady,
                    ),
                ]
            });
        }
        NativePresentResult::Immediate => {
            if !promote_immediate_and_publish(scene_history, server) {
                return Err(io::Error::other(
                    "immediate compatibility presentation has no rendered scene snapshot",
                )
                .into());
            }
            let transaction_id = compatibility_transaction_id.ok_or_else(|| {
                io::Error::other("immediate compatibility presentation has no transaction")
            })?;
            complete_immediate_output_transaction(
                output_transactions,
                presentation_trace,
                server,
                transaction_id,
                MonotonicTimestampNs::new(monotonic_now_ns()?),
            )?;
            frame_scheduler.note_immediate_completion();
        }
        NativePresentResult::Noop => {
            debug_assert!(compatibility_transaction_id.is_none());
            perf.log("native.frame_skip", || {
                vec![
                    NativePerfField::str("reason", "ready_submit_without_ready_frame"),
                    NativePerfField::bool("scanout_ready", scanout.ready_frame_queued()),
                ]
            });
            frame_scheduler.note_immediate_completion();
        }
    }
    Ok(ReadySubmissionResult::Submitted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egl_renderer::{EglSceneFrameCommit, native_fence::NativeRenderFence};
    use crate::native_output::presentation::plane::{
        FrozenCursorTestPolicy, FrozenPrimaryCursorPlan, FrozenPrimaryCursorPresentation,
        PresentedCursorDelivery,
    };
    use crate::native_output::runtime::{
        NativeFrameSceneSnapshot, NativeSceneHistory,
        validate_reconfiguration_frame_ownership_for_swapchain,
    };
    use crate::native_output::scanout::OutputFrameKey;
    use crate::native_output::{NativeCursorDamageBounds, NativeSceneSnapshot};
    use drm_sys::drm_mode_modeinfo;
    use oblivion_one::compositor::{
        CompositorFrameBatchId, PresentationFrameSnapshot, SurfaceDamagePresentation,
    };
    use oblivion_one::native::OutputEpochId;
    use oblivion_one::native::scheduler::NativeFrameScheduler;
    use oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::time::Duration;

    fn test_render_fence() -> (NativeRenderFence, OwnedFd) {
        let mut pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        (NativeRenderFence::from_submission_fd(unsafe { OwnedFd::from_raw_fd(pipe[0]) }),
            unsafe { OwnedFd::from_raw_fd(pipe[1]) })
    }

    fn test_mode() -> drm_mode_modeinfo {
        drm_mode_modeinfo {
            clock: 325_000,
            hdisplay: 1920,
            hsync_start: 2008,
            hsync_end: 2052,
            htotal: 2080,
            vdisplay: 1080,
            vsync_start: 1084,
            vsync_end: 1089,
            vtotal: 1111,
            ..drm_mode_modeinfo::default()
        }
    }

    fn ready_pull_in_owner_case(
        pacing_ready: bool,
        scheduler_ready: bool,
        scheduler_target_mismatch: bool,
        transaction_target_mismatch: bool,
        worker_reservation_conflict: bool,
        active_predictive_attempt: bool,
    ) {
        let render_ahead = false;
        let atomic_commit_pending = false;
        let can_queue_worker_next = true;
        assert!(
            !oblivion_one::native::scheduler::rendered_primary_must_wait_for_lane(
                render_ahead,
                atomic_commit_pending,
                can_queue_worker_next,
            )
        );

        let refresh = Duration::from_nanos(6_060_606);
        let presented_at = MonotonicTimestampNs::new(1_000_000_000);
        let mut presentation_deadline = PresentationDeadlinePlanner::new(refresh);
        presentation_deadline.note_presented(presented_at);
        let old_target = presentation_deadline
            .plan_normal(
                MonotonicTimestampNs::new(1_001_000_000),
                Duration::from_nanos(5_807_000),
            )
            .expect("conservative pre-render target");
        assert_eq!(old_target.sequence, 3);

        let presentation_timing = KmsPresentationTimingModel::new(
            KmsModeTiming::from_mode(&test_mode(), refresh.as_nanos() as u64),
            1,
        );
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            OutputSlotSet::new([
                OutputSlotId::new(0).unwrap(),
                OutputSlotId::new(1).unwrap(),
                OutputSlotId::new(2).unwrap(),
            ])
            .unwrap(),
            OutputSlotId::new(0).unwrap(),
            1,
        )
        .unwrap();
        let frontier = oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
            sequence: 1,
            presentation_time: presented_at,
            clock_generation: 1,
        };
        swapchain
            .note_physical_primary_presentation(frontier)
            .unwrap();

        let slot = swapchain.acquire_render_slot().unwrap();
        let frame_id = swapchain.next_frame_id();
        let transaction_id = OutputTransactionId::new(
            std::num::NonZeroU64::new(frame_id).expect("test transaction ID is nonzero"),
        );
        let protocol_batch_id = CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(frame_id).expect("test batch ID is nonzero"),
        );
        let frame_now = MonotonicTimestampNs::new(frame_id);
        let (fence, fence_signal) = test_render_fence();
        swapchain
            .finish_render_owned(RenderedOutputFrame {
                overlay_plan: None,
                output_id: swapchain.output_id(),
                id: frame_id,
                transaction_id,
                slot,
                framebuffer_id: FramebufferId::new(42).unwrap(),
                render_generation: 1,
                pool_generation: 1,
                reservation: FramePresentationReservation::Fixed(old_target),
                presentation_timing: KmsPresentationTiming::Fixed(
                    KmsSubmitWindow::try_new(
                        old_target.presentation_time.get(),
                        old_target.submit_not_before().get(),
                        0,
                        0,
                    )
                    .unwrap(),
                ),
                render_fence: fence,
                fence_timing_evidence: None,
                scene_commit: EglSceneFrameCommit::empty_for_test(),
                surface_damage: SurfaceDamagePresentation::default(),
                protocol_batch_id,
                composite_started_at: frame_now,
                rendered_at: frame_now,
                deferred_o1_binding_timing: None,
                client_commit_ns: None,
                callback_reaction_ns: None,
                callback_admission_ns: None,
                callback_surface_id: None,
                hardware_cursor_surface_id: None,
                cpu_prepass_duration_ns: 0,
                cpu_encode_duration_ns: 0,
                frozen_cursor_plan: FrozenPrimaryCursorPlan {
                    delivery: PresentedCursorDelivery::Hidden,
                    primary_presentation: FrozenPrimaryCursorPresentation::Preserve,
                    cursor_test_policy: FrozenCursorTestPolicy::Skip,
                },
                frozen_cursor_plane_owner: None,
                frozen_cursor_trace_reveal: None,
                o1_admission: None,
            })
            .unwrap();

        let transaction = OutputTransaction::composited(
            oblivion_one::core::OutputId::from_raw(1).expect("test output id"),
            transaction_id,
            1,
            frame_now,
            old_target,
            NativeOutputPacingMode::PredictiveTriple,
            frame_id,
            1,
            1,
            slot,
            42,
            None,
            protocol_batch_id,
        )
        .unwrap();
        let mut output_transactions = OutputTransactionLedger::with_capacities(8, 8);
        output_transactions.insert(transaction).unwrap();
        output_transactions
            .mark_ready(transaction_id, frame_now)
            .unwrap();
        assert_eq!(
            swapchain
                .ready_identity()
                .and_then(|identity| identity.fixed_target()),
            Some(old_target)
        );

        let mut frame_pacing = NativeFramePacing::from_env();
        frame_pacing.queue_visual(frame_id, 1);
        let before = swapchain.ready_identity().expect("physical READY identity");
        if active_predictive_attempt {
            frame_pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
            frame_pacing
                .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
                .expect("active frame creates one Predictive O1 attempt");
            frame_pacing
                .bind_predictive_o1(before)
                .expect("Predictive O1 attempt binds the exact Fixed snapshot");
        } else {
            frame_pacing
                .note_render_started(NativeOutputPacingMode::PredictiveTriple, false)
                .unwrap();
            frame_pacing
                .bind_physical_output_frame(before)
                .expect("pacing binds the exact rendered physical frame");
        }
        if pacing_ready {
            frame_pacing.note_render_ready();
            frame_pacing.note_ready_frame(frame_now.get(), false);
        }
        let predictive_attempt_before = if pacing_ready {
            frame_pacing.ready_predictive_attempt_id()
        } else {
            frame_pacing.active_predictive_attempt_id()
        };
        let mut frame_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
        if scheduler_ready {
            let mut scheduler_target = old_target;
            if scheduler_target_mismatch {
                scheduler_target.sequence = scheduler_target.sequence.saturating_add(1);
            }
            frame_scheduler.note_ready_frame(Some(scheduler_target));
        }
        let expected_target = presentation_deadline
            .ready_target_pull_in(
                MonotonicTimestampNs::new(1_003_000_000),
                ReadyPresentationServiceEstimate::new(
                    300_000,
                    presentation_timing.apply_guard_ns(),
                ),
                frontier,
                old_target,
            )
            .unwrap()
            .replacement_target();
        if transaction_target_mismatch {
            output_transactions
                .replace_ready_target(transaction_id, old_target, expected_target)
                .expect("test deliberately changes only the transaction target");
        }
        let confirmed = ConfirmedKmsPresentationState {
            mode: OutputPresentationMode::Vsync,
            content_type: DrmContentType::Graphics,
            output_generation: 1,
        };
        let bypass_claim = super::super::cycle::protected_ready_bypass_claim(
            &swapchain, &output_transactions, &presentation_deadline, 1, confirmed, Some(old_target));
        assert_eq!(bypass_claim.is_some(), !transaction_target_mismatch,
            "READY bypass must protect the exact ledger claim");
        assert!(super::super::cycle::protected_ready_bypass_claim(
            &swapchain, &output_transactions, &presentation_deadline, 2, confirmed, Some(old_target)).is_none());
        assert!(super::super::cycle::protected_ready_bypass_claim(
            &swapchain, &output_transactions, &presentation_deadline, 1, confirmed, Some(expected_target)).is_none());
        let key = OutputFrameKey::from(&before);
        let mut bypass_budget = super::super::cycle::ReadyBypassBudget::default();
        assert!(bypass_budget.available(key));
        assert!(!swapchain.ready_render_fence_is_signaled().unwrap());
        let original_fence = swapchain.ready_render_fence_fd();
        if let Some(claim) = bypass_claim {
            use crate::native_output::kms_worker::{KmsCommitExecutor, KmsCommitJob, KmsWorkerSubmission, KmsWorkerSubmitFailure};
            struct NoSubmit;
            impl KmsCommitExecutor for NoSubmit {
                fn submit(&self, _: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
                    panic!("READY bypass inspection must not submit")
                }
            }
            let worker = KmsCommitWorkerHandle::start(std::sync::Arc::new(NoSubmit)).unwrap();
            let offer = super::super::cycle::ready_bypass_offer(claim, &swapchain, &bypass_budget, &worker).unwrap();
            assert!(offer.fence_pending);
            assert_eq!(offer.key, key);
            assert_eq!(swapchain.ready_render_fence_fd(), original_fence);
            assert_eq!(swapchain.ready_identity(), Some(before));
            use std::os::fd::AsRawFd;
            let byte = 1u8;
            assert_eq!(unsafe { libc::write(fence_signal.as_raw_fd(), (&byte as *const u8).cast(), 1) }, 1);
            assert!(swapchain.ready_render_fence_is_signaled().unwrap());
            let offer = super::super::cycle::ready_bypass_offer(claim, &swapchain, &bypass_budget, &worker).unwrap();
            assert!(!offer.fence_pending);
            drop(fence_signal);
            assert!(super::super::cycle::ready_bypass_offer(claim, &swapchain, &bypass_budget, &worker).is_none());
            assert_eq!(worker.metrics_snapshot().fence_speculation_blocks, 1);
            bypass_budget.consume(key);
            assert!(super::super::cycle::ready_bypass_offer(claim, &swapchain, &bypass_budget, &worker).is_none());
            assert_eq!(worker.metrics_snapshot().hol_fairness_blocks, 1);
            worker.request_quiesce();
            worker.join().unwrap();
        } else {
            drop(fence_signal);
            bypass_budget.consume(key);
        }
        let mut rebase = before;
        rebase.reservation = FramePresentationReservation::Fixed(expected_target);
        assert!(!bypass_budget.available(OutputFrameKey::from(&rebase)));
        let mut new_frame = key;
        new_frame.frame_id += 1;
        assert!(bypass_budget.available(new_frame));
        bypass_budget.consume(new_frame);
        assert!(!bypass_budget.available(new_frame));
        let conflicting_worker_ticket = worker_reservation_conflict.then(|| {
            frame_pacing
                .reserve_worker_submission(false)
                .expect("worker pacing reservation succeeds")
                .expect("active physical owner receives a worker ticket")
        });

        let mut wrong_source = before;
        let other_fixed_target = presentation_deadline
            .plan_normal(
                MonotonicTimestampNs::new(1_020_000_000),
                Duration::from_nanos(100_000),
            )
            .expect("distinct binding target for exact source identity check");
        wrong_source.reservation = FramePresentationReservation::Fixed(other_fixed_target);
        assert_eq!(
            OutputFrameKey::from(&wrong_source),
            OutputFrameKey::from(&before)
        );
        let mut replacement_identity = before;
        replacement_identity.reservation = FramePresentationReservation::Fixed(expected_target);
        assert!(
            frame_pacing
                .prepare_fixed_target_physical_metadata_rebase(wrong_source, replacement_identity)
                .is_err(),
            "same frame ID and OutputFrameKey do not excuse a different full source snapshot"
        );
        let mut changed_key = replacement_identity;
        changed_key.frame_id = changed_key.frame_id.saturating_add(1);
        assert!(
            frame_pacing
                .prepare_fixed_target_physical_metadata_rebase(before, changed_key)
                .is_err(),
            "Fixed target metadata rebase preserves OutputFrameKey"
        );
        let replacement_submit_window = presentation_timing
            .submit_window(
                expected_target.presentation_time.get(),
                1_003_000_000,
                300_000,
            )
            .expect("replacement target has a matching submit window");
        assert!(
            swapchain
                .prepare_ready_target_replacement(
                    before,
                    other_fixed_target,
                    expected_target,
                    replacement_submit_window,
                )
                .is_err(),
            "swapchain preflight rejects an unexpected old target"
        );
        let old_submit_window = presentation_timing
            .submit_window(old_target.presentation_time.get(), 1_003_000_000, 300_000)
            .expect("old target has a matching submit window");
        assert!(swapchain
            .prepare_ready_target_replacement(
                before,
                old_target,
                old_target,
                old_submit_window,
            )
            .is_err(), "swapchain preflight rejects a replacement that is not earlier");

        let output_id = before.output_id;
        let make_scene = |scene_frame_id, render_generation| NativeFrameSceneSnapshot {
            output_id,
            frame_id: scene_frame_id,
            render_generation,
            scene: NativeSceneSnapshot::from_surfaces_with_scene_nodes(&[], &[], Vec::new(), &[]),
            cursor_damage: NativeCursorDamageBounds::default(),
            presentation: PresentationFrameSnapshot::empty_for_output(output_id),
            lifecycle: LifecycleFrameSnapshot::default(),
            canonical_scene_evidence: None,
            window_exit_evidence: Vec::new(),
        };
        let mut scene_history = NativeSceneHistory::new(make_scene(0, 0));
        assert!(scene_history.replace_ready(make_scene(frame_id, before.render_generation)));
        let scene_identity_before = scene_history.ready_frame_identity();

        if scheduler_target_mismatch || transaction_target_mismatch || worker_reservation_conflict {
            let before_transaction_target = output_transactions
                .transaction(transaction_id)
                .unwrap()
                .descriptor()
                .fixed_target();
            let before_pacing_identity = frame_pacing.unsubmitted_physical_identity();
            let wrong_scheduler_target = frame_scheduler.ready_target();
            let result = pull_ready_frame_into_reachable_opportunity_on_swapchain(
                &mut swapchain,
                &mut output_transactions,
                &presentation_deadline,
                &presentation_timing,
                &mut frame_pacing,
                &mut frame_scheduler,
                MonotonicTimestampNs::new(1_003_000_000),
                1,
                300_000,
            )
            .unwrap();
            assert_eq!(result, ReadyPullInResult::RejectedIdentity);
            assert_eq!(swapchain.ready_identity(), Some(before));
            assert_eq!(
                output_transactions
                    .transaction(transaction_id)
                    .unwrap()
                    .descriptor()
                    .fixed_target(),
                before_transaction_target
            );
            assert_eq!(
                frame_pacing.unsubmitted_physical_identity(),
                before_pacing_identity
            );
            assert_eq!(frame_scheduler.ready_target(), wrong_scheduler_target);
            assert_eq!(
                frame_pacing.worker_reservation_ticket(),
                conflicting_worker_ticket
            );
            assert_eq!(scene_history.ready_frame_identity(), scene_identity_before);
            return;
        }

        let pull_in = pull_ready_frame_into_reachable_opportunity_on_swapchain(
            &mut swapchain,
            &mut output_transactions,
            &presentation_deadline,
            &presentation_timing,
            &mut frame_pacing,
            &mut frame_scheduler,
            MonotonicTimestampNs::new(1_003_000_000),
            1,
            300_000,
        )
        .unwrap();
        assert_eq!(pull_in, ReadyPullInResult::PulledIn);

        let after = swapchain
            .ready_identity()
            .expect("same physical READY frame");
        assert_eq!(OutputFrameKey::from(&before), OutputFrameKey::from(&after));
        assert_eq!(after.fixed_target(), Some(expected_target));
        assert_eq!(after.frame_id, before.frame_id);
        assert_eq!(after.transaction_id, before.transaction_id);
        assert_eq!(after.protocol_batch_id, before.protocol_batch_id);
        assert_eq!(after.slot, before.slot);
        assert_eq!(after.framebuffer_id, before.framebuffer_id);
        assert_eq!(after.render_generation, before.render_generation);
        assert_eq!(after.pool_generation, before.pool_generation);
        assert_eq!(scene_history.ready_frame_identity(), scene_identity_before);
        assert_eq!(
            output_transactions
                .transaction(transaction_id)
                .unwrap()
                .descriptor()
                .fixed_target(),
            Some(expected_target)
        );
        assert_eq!(frame_pacing.unsubmitted_physical_identity(), Some(after));
        let predictive_attempt_after = if pacing_ready {
            frame_pacing.ready_predictive_attempt_id()
        } else {
            frame_pacing.active_predictive_attempt_id()
        };
        assert_eq!(predictive_attempt_after, predictive_attempt_before);
        if let Some(attempt_id) = predictive_attempt_before {
            assert_eq!(
                frame_pacing.predictive_o1_physical_identity_for_test(attempt_id),
                Some(after),
                "fixed target rebasing retains the existing lifecycle snapshot"
            );
            assert_eq!(frame_pacing.predictive_o1_active_entries_for_test(), 1);
        }
        assert_eq!(frame_scheduler.ready_frame_queued(), scheduler_ready);
        assert_eq!(
            frame_scheduler.ready_target(),
            scheduler_ready.then_some(expected_target)
        );
        if pacing_ready && scheduler_ready {
            validate_reconfiguration_frame_ownership_for_swapchain(
                &swapchain,
                OutputEpochId::initial(),
                &scene_history,
                &frame_pacing,
                &frame_scheduler,
                &output_transactions,
            )
            .expect("strict READY validation accepts the rebased Fixed target");
        }
        let ready_window = swapchain.ready_submit_window().expect("N+1 ready window");
        assert_eq!(
            ready_window.target_presentation_ns(),
            expected_target.presentation_time.get()
        );
        assert_eq!(ready_window.earliest_submit_ns(), 1_003_000_000);

        // This is the lane-free handoff: the active pacing identity is
        // reserved only after the READY target has been replaced.
        let ticket = frame_pacing
            .reserve_worker_submission(pacing_ready)
            .unwrap()
            .expect("lane-free frame reaches worker reservation");
        assert_eq!(ticket.frame_id().get(), frame_id);
        assert_eq!(ticket.ready_submit(), pacing_ready);
        assert_eq!(ticket.physical_identity(), Some(after));
        assert_eq!(ticket.predictive_attempt_id(), predictive_attempt_before);
        assert_eq!(
            output_transactions
                .transaction(transaction_id)
                .unwrap()
                .descriptor()
                .fixed_target(),
            Some(expected_target)
        );
    }

    #[test]
    fn fixed_ready_pull_in_rebases_ready_transaction_swapchain_pacing_and_scheduler_owners() {
        ready_pull_in_owner_case(true, true, false, false, false, false);
    }

    #[test]
    fn lane_free_ready_pull_in_rebases_active_pacing_without_fabricating_scheduler_ready() {
        ready_pull_in_owner_case(false, false, false, false, false, true);
    }

    #[test]
    fn ready_target_pull_in_preflight_failure_leaves_every_owner_unchanged() {
        ready_pull_in_owner_case(true, true, true, false, false, false);
    }

    #[test]
    fn fixed_pull_in_rejects_a_transaction_target_that_does_not_match_swapchain() {
        ready_pull_in_owner_case(true, true, false, true, false, false);
    }

    #[test]
    fn fixed_pull_in_rejects_a_worker_owned_pacing_capability() {
        ready_pull_in_owner_case(false, false, false, false, true, true);
    }
}
