use super::cycle::direct_fallback::DirectFallbackTracker;
use super::kms_worker::{WorkerQueueOutcome, queue_explicit_composited_frame, queue_plane_delta};
pub(super) use super::plane_cycle::cursor_worker_opportunities;
use super::presentation_cursor::{
    RuntimePlanePlan, cursor_reveal_trace_snapshot, cursor_reveal_trace_snapshot_from_presented,
    cursor_source_for_trace, presented_delivery_for_plan,
};
use super::presentation_transactions::{
    DirectTerminalCallbackDisposition, direct_terminal_callback_owner_leaks,
    plane_delta_presentation, present_compatibility_frame, settle_failed_output_transaction,
    submit_plane_delta,
};
use super::*;
use crate::native_output::kms_worker::{
    KmsBundleOwners, KmsCommitAdmissionPermit, KmsCommitEnqueueFailure, KmsCommitJob,
    KmsCommitTestPolicy, KmsCommitWorkerHandle, KmsCursorUpdate, KmsPrimaryCursorPresentation,
    KmsPrimaryUpdate, KmsTestOnlyPolicy, KmsValidationBase, KmsWorkerAdmissionError,
    PendingBundleSnapshot,
};
use crate::native_output::presentation::plane::{
    CursorRevision, CursorSource, FrozenCursorTestPolicy, FrozenPrimaryCursorPresentation,
};
use oblivion_one::compositor::{AnimationTime, PresentedFramePublication, PresentedLifecycleScene};
use oblivion_one::native::kms::FramebufferId;

#[expect(
    clippy::too_many_arguments,
    reason = "presentation trace fields map one-to-one to the scene identity event"
)]
pub(super) fn record_composited_scene_identity(
    presentation_trace: &mut PresentationTransactionTraceRing,
    transaction_id: OutputTransactionId,
    frame_id: u64,
    render_generation: u64,
    resolved_scene_signature: u64,
    render_damage_signature: u64,
    repair_damage_signature: u64,
    presented_at_render_frame_id: Option<u64>,
    framebuffer_slot: u8,
    buffer_age: Option<u32>,
) -> NativeResult<()> {
    presentation_trace.push(PresentationTransactionEvent::SceneIdentity {
        transaction_id,
        timestamp_ns: monotonic_now_ns()?,
        frame_id,
        render_generation,
        resolved_scene_signature,
        snapshot_scene_signature: resolved_scene_signature,
        render_damage_signature,
        repair_damage_signature,
        presented_at_render_frame_id,
        framebuffer_slot,
        buffer_age,
    });
    Ok(())
}

/// Canonical scene and window-exit evidence an Atomic frame carries from its
/// resolved scene to the READY scene history.
#[derive(Default)]
pub(super) struct AtomicSceneEvidence {
    pub(super) canonical_scene: Option<oblivion_one::compositor::PresentedCanonicalSceneSnapshot>,
    pub(super) window_exits: Vec<oblivion_one::compositor::WindowExitFrameEvidence>,
}

pub(super) fn replace_atomic_ready_scene(
    scene_history: &mut NativeSceneHistory,
    resolved_snapshot: NativeSceneSnapshot,
    physical_owner: crate::native_output::scanout::OutputFrameIdentitySnapshot,
    presentation: oblivion_one::compositor::PresentationFrameSnapshot,
    lifecycle: oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot,
    evidence: AtomicSceneEvidence,
    cursor: (
        Option<NativeClientCursorDamageState>,
        Option<NativeDamageRect>,
    ),
) -> NativeResult<()> {
    if scene_history.output_id() != physical_owner.output_id {
        return Err(io::Error::other(format!(
            "Atomic READY scene output mismatch: scene_history={:?} physical_ready={:?}",
            scene_history.output_id(),
            physical_owner,
        ))
        .into());
    }
    let cursor_damage = scene_history.cursor_damage(cursor);
    let scene_owner = (physical_owner.frame_id, physical_owner.render_generation);
    if !scene_history.replace_ready(NativeFrameSceneSnapshot {
        output_id: physical_owner.output_id,
        frame_id: physical_owner.frame_id,
        render_generation: physical_owner.render_generation,
        scene: resolved_snapshot,
        cursor_damage,
        presentation,
        lifecycle,
        canonical_scene_evidence: evidence.canonical_scene,
        window_exit_evidence: evidence.window_exits,
    }) || scene_history.ready_frame_identity() != Some(scene_owner)
    {
        return Err(io::Error::other(format!(
            "Atomic READY scene publication did not retain its physical owner: physical_ready={:?} scene_ready={:?}",
            physical_owner,
            scene_history.ready_frame_identity(),
        ))
        .into());
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "rendered-scene bookkeeping keeps the trace and scene-history fields explicit"
)]
pub(super) fn record_atomic_rendered_scene(
    scene_history: &mut NativeSceneHistory,
    presentation_trace: &mut PresentationTransactionTraceRing,
    physical_owner: crate::native_output::scanout::OutputFrameIdentitySnapshot,
    resolved_snapshot: NativeSceneSnapshot,
    presentation: oblivion_one::compositor::PresentationFrameSnapshot,
    lifecycle: oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot,
    evidence: AtomicSceneEvidence,
    resolved_scene_signature: u64,
    render_damage_signature: u64,
    repair_damage_signature: u64,
    presented_at_render_frame_id: Option<u64>,
    framebuffer_slot: u8,
    cursor: (
        Option<NativeClientCursorDamageState>,
        Option<NativeDamageRect>,
    ),
    buffer_age: Option<u32>,
) -> NativeResult<()> {
    replace_atomic_ready_scene(
        scene_history,
        resolved_snapshot,
        physical_owner,
        presentation,
        lifecycle,
        evidence,
        cursor,
    )?;
    record_composited_scene_identity(
        presentation_trace,
        physical_owner.transaction_id,
        physical_owner.frame_id,
        physical_owner.render_generation,
        resolved_scene_signature,
        render_damage_signature,
        repair_damage_signature,
        presented_at_render_frame_id,
        framebuffer_slot,
        buffer_age,
    )
}

pub(super) struct AtomicRenderedOutcomeContext<'a> {
    pub(super) explicit: &'a mut crate::native_output::scanout::AtomicEglGbmScanout,
    pub(super) server: &'a mut OwnCompositorServer,
    pub(super) frame_pacing: &'a mut NativeFramePacing,
    pub(super) frame_scheduler: &'a mut NativeFrameScheduler,
    pub(super) dmabuf_gpu_release_registry: &'a mut DmabufGpuReleaseRegistry,
    pub(super) event_loop: &'a mut NativeEventLoop,
    pub(super) scene_history: &'a mut NativeSceneHistory,
    pub(super) presentation_trace: &'a mut PresentationTransactionTraceRing,
    pub(super) render_telemetry: &'a mut NativeRenderTelemetry,
    pub(super) frame_rendered: &'a mut bool,
    pub(super) release_safety: DmabufGpuReleaseSafety,
    pub(super) release_lease_id: Option<oblivion_one::compositor::DmabufGpuReleaseLeaseId>,
    pub(super) finish_render_work_on_failure: bool,
    pub(super) atomic_commit_pending: bool,
}

pub(super) struct AtomicRenderedOutcomeSettlement {
    pub(super) frame_id: u64,
    pub(super) transaction_id: OutputTransactionId,
    pub(super) protocol_batch_id: oblivion_one::compositor::CompositorFrameBatchId,
    pub(super) deferred_o1_binding_failure:
        Option<crate::native_output::scanout::DeferredO1BindingFailure>,
    pub(super) ready_at_ns: u64,
    pub(super) waits_for_target: bool,
}

pub(super) fn settle_atomic_rendered_outcome(
    context: AtomicRenderedOutcomeContext<'_>,
    outer: &mut super::presentation_cycle::AtomicRenderOuterContinuation,
    outcome: crate::native_output::scanout::AtomicFrameRenderOutcome,
) -> NativeResult<AtomicRenderedOutcomeSettlement> {
    let crate::native_output::scanout::AtomicFrameRenderOutcome::Rendered {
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
    } = outcome
    else {
        return Err(
            io::Error::other("common rendered settlement received a non-rendered outcome").into(),
        );
    };

    let physical_identity = match context.explicit.swapchain() {
        Ok(swapchain) => swapchain
            .ready_identity()
            .ok_or_else(|| io::Error::other("rendered Atomic frame has no physical identity")),
        Err(error) => Err(error),
    };
    let physical_identity = match physical_identity {
        Ok(identity) => identity,
        Err(error) => {
            if context.finish_render_work_on_failure {
                context.explicit.finish_render_work();
            }
            return Err(io::Error::other(format!(
                "rendered Atomic outcome has no physical READY identity; pacing ownership remains held: cause={error} active_pacing_owner={:?}",
                context.frame_pacing.active,
            ))
            .into());
        }
    };
    if physical_identity.frame_id != frame_id
        || physical_identity.transaction_id != transaction_id
        || physical_identity.protocol_batch_id != protocol_batch_id
    {
        if context.finish_render_work_on_failure {
            context.explicit.finish_render_work();
        }
        return Err(io::Error::other(format!(
            "rendered Atomic outcome disagrees with physical READY owner: physical_ready={physical_identity:?} outcome_frame={frame_id} outcome_transaction={} outcome_protocol_batch={}",
            transaction_id.get(),
            protocol_batch_id.get(),
        ))
        .into());
    }
    if let Err(error) = context
        .frame_pacing
        .bind_physical_output_frame(physical_identity)
    {
        if context.finish_render_work_on_failure {
            context.explicit.finish_render_work();
        }
        return Err(io::Error::other(format!(
            "cannot bind rendered Atomic frame to pacing owner: cause={error} physical_ready={physical_identity:?} active_pacing_owner={:?}",
            context.frame_pacing.active,
        ))
        .into());
    }
    context.frame_pacing.note_render_ready();
    if context.presentation_trace.enabled()
        && let Ok(swapchain) = context.explicit.swapchain()
        && let Some((started_at, rendered_at)) = swapchain.ready_render_timestamps()
    {
        context
            .presentation_trace
            .push(PresentationTransactionEvent::RenderStarted {
                transaction_id,
                timestamp_ns: started_at.get(),
            });
        context
            .presentation_trace
            .push(PresentationTransactionEvent::RenderCompleted {
                transaction_id,
                timestamp_ns: rendered_at.get(),
            });
    }
    if let Some(advanced_intervals) = deferred_o1_binding_advanced_intervals {
        context
            .frame_pacing
            .note_predictive_binding_after_render_completion(advanced_intervals);
    }
    let settled_lifecycle_releases = context
        .server
        .settle_lifecycle_precapture_for_rendered_frame(protocol_batch_id, &lifecycle_snapshot);
    let mut lease_id = context.release_lease_id;
    if settled_lifecycle_releases > 0 && lease_id.is_none() {
        lease_id = Some(context.dmabuf_gpu_release_registry.allocate_lease_id()?);
    }
    let _ = arm_composited_dmabuf_release(
        context.dmabuf_gpu_release_registry,
        context.server,
        context.explicit,
        context.release_safety,
        context.event_loop,
        protocol_batch_id,
        lease_id,
        transaction_id,
    )?;
    if outer
        .o1_admission
        .is_some_and(|admission| admission.used_extra_credit)
    {
        context.frame_pacing.note_o1_credit2_extra_credit_consumed();
    }
    let presentation = outer
        .presentation_snapshot
        .take()
        .ok_or_else(|| io::Error::other("Atomic render continuation lost presentation snapshot"))?;
    let cursor = outer
        .cursor_damage
        .take()
        .ok_or_else(|| io::Error::other("Atomic render continuation lost cursor damage"))?;
    let presented_frame_id = context.scene_history.presented_frame_id();
    record_atomic_rendered_scene(
        context.scene_history,
        context.presentation_trace,
        physical_identity,
        resolved_snapshot,
        presentation,
        lifecycle_snapshot,
        AtomicSceneEvidence {
            canonical_scene: outer.canonical_scene_evidence.take(),
            window_exits: std::mem::take(&mut outer.window_exit_evidence),
        },
        resolved_scene_signature,
        render_damage_signature,
        repair_damage_signature,
        presented_frame_id,
        framebuffer_slot,
        cursor,
        repaint_stats.buffer_age,
    )?;
    // Same READY owner and stats for synchronous and worker paths.
    // No retrospective target is treated as an admission-time deadline.
    if repaint_stats.effect_cost_eligible_passes != 0
        && let Some(target) = physical_identity.fixed_target()
        && let Ok(swapchain) = context.explicit.swapchain()
        && let Some(window) = swapchain.ready_submit_window()
        && let Some((started_at, _)) = swapchain.ready_render_timestamps()
    {
        super::effect_deadline::observe_atomic_render(
            frame_id,
            transaction_id.get(),
            target,
            window,
            outer.frame_target_at_admission,
            started_at.get(),
            outer.render_ahead,
            &repaint_stats,
        );
    }
    context.render_telemetry.record_rendered(
        render_us,
        repaint_stats,
        outer.output_width,
        outer.output_height,
    );
    context.frame_scheduler.consume_visual_work();
    *context.frame_rendered = true;

    let trace_timestamp_ns = monotonic_now_ns()?;
    context
        .presentation_trace
        .push(PresentationTransactionEvent::TransactionBuilt {
            transaction_id,
            timestamp_ns: trace_timestamp_ns,
        });
    context
        .presentation_trace
        .push(PresentationTransactionEvent::AcquireReady {
            transaction_id,
            timestamp_ns: trace_timestamp_ns,
        });
    let waits_for_target = oblivion_one::native::scheduler::rendered_primary_must_wait_for_lane(
        outer.render_ahead,
        context.atomic_commit_pending,
        outer.can_queue_worker_next,
    );
    let ready_at_ns = monotonic_now_ns()?;
    Ok(AtomicRenderedOutcomeSettlement {
        frame_id,
        transaction_id,
        protocol_batch_id,
        deferred_o1_binding_failure,
        ready_at_ns,
        waits_for_target,
    })
}

pub(super) struct AtomicNonRenderedOutcomeContext<'a> {
    pub(super) server: &'a mut OwnCompositorServer,
    pub(super) frame_pacing: &'a mut NativeFramePacing,
    pub(super) frame_scheduler: &'a mut NativeFrameScheduler,
    pub(super) dmabuf_gpu_release_registry: &'a mut DmabufGpuReleaseRegistry,
    pub(super) event_loop: &'a mut NativeEventLoop,
    pub(super) render_telemetry: &'a mut NativeRenderTelemetry,
    pub(super) last_rendered_scene_generation: &'a mut u64,
    pub(super) presentation_deadline:
        &'a mut oblivion_one::native::presentation_deadline::PresentationDeadlinePlanner,
    pub(super) scheduled_presentation_target:
        &'a mut Option<crate::native_output::PresentationTarget>,
    pub(super) queued_redraw_requested: &'a mut bool,
    pub(super) last_acquire_ready_at_ns: &'a mut Option<u64>,
    pub(super) render_demand_coalesced_count: u64,
    pub(super) frame_completed: &'a mut bool,
    pub(super) perf: crate::native_output::NativePerfLogger,
    pub(super) release_safety: DmabufGpuReleaseSafety,
    pub(super) accepted_clients: Option<usize>,
    pub(super) pending_frame_work: Option<bool>,
}

pub(super) fn settle_atomic_nonrendered_outcome(
    context: AtomicNonRenderedOutcomeContext<'_>,
    outer: &super::presentation_cycle::AtomicRenderOuterContinuation,
    outcome: crate::native_output::scanout::AtomicFrameRenderOutcome,
) -> NativeResult<()> {
    match outcome {
        crate::native_output::scanout::AtomicFrameRenderOutcome::Skipped {
            reason,
            render_us,
            dmabuf_gpu_release,
        } => {
            context
                .frame_pacing
                .note_predictive_o1_other_safe_abandonment();
            context.frame_pacing.cancel_unsubmitted_render();
            if let Some((lease_id, release_fence)) = dmabuf_gpu_release {
                let completion_fd = release_fence.duplicate_completion_fd();
                match completion_fd {
                    Ok(completion_fd) => {
                        match context.dmabuf_gpu_release_registry.register_with_origin(
                            lease_id,
                            completion_fd,
                            context.event_loop,
                            DmabufGpuReleaseOrigin::NoVisual,
                            0,
                            monotonic_now_ns().unwrap_or(0),
                        ) {
                            Ok(_) => {
                                context
                                    .dmabuf_gpu_release_registry
                                    .note_no_visual_fence_only();
                                if context.server.explicit_release_signal_retry_count() == 0 {
                                    context.dmabuf_gpu_release_registry.complete_retry();
                                } else {
                                    context.dmabuf_gpu_release_registry.retry_after_failure(
                                        DmabufReleaseRetryReason::ExplicitReleaseSignalFailed,
                                        monotonic_now_ns()?,
                                    );
                                }
                            }
                            Err(_) => {
                                context
                                    .dmabuf_gpu_release_registry
                                    .note_registration_failure();
                                context.server.requeue_dmabuf_gpu_release_lease(lease_id);
                                context.dmabuf_gpu_release_registry.retry_after_failure(
                                    DmabufReleaseRetryReason::ReactorRegistrationFailed,
                                    monotonic_now_ns()?,
                                );
                            }
                        }
                    }
                    Err(_) => {
                        context
                            .dmabuf_gpu_release_registry
                            .note_completion_fd_failure();
                        context.server.requeue_dmabuf_gpu_release_lease(lease_id);
                        context.dmabuf_gpu_release_registry.retry_after_failure(
                            DmabufReleaseRetryReason::CompletionFdDuplicationFailed,
                            monotonic_now_ns()?,
                        );
                    }
                }
            } else if context.server.explicit_release_signal_retry_count() > 0 {
                context.dmabuf_gpu_release_registry.retry_after_failure(
                    DmabufReleaseRetryReason::ExplicitReleaseSignalFailed,
                    monotonic_now_ns()?,
                );
            } else if context.server.retryable_deferred_dmabuf_release_count() > 0 {
                let retry_reason = if context.release_safety.permits_compositor_gpu_release() {
                    DmabufReleaseRetryReason::NoGpuProofAvailable
                } else {
                    DmabufReleaseRetryReason::DirectKmsOwnershipBlocked
                };
                context
                    .dmabuf_gpu_release_registry
                    .retry_after_failure(retry_reason, monotonic_now_ns()?);
            }
            context.render_telemetry.record_skipped(render_us);
            context.frame_scheduler.note_immediate_completion();
            *context.frame_completed = true;
            super::commit_timing::retire_logical_scene_generation(
                context.last_rendered_scene_generation,
                outer.scene_generation,
                true,
            );
            context.presentation_deadline.clear_scheduled_target();
            *context.scheduled_presentation_target = None;
            if context.render_demand_coalesced_count == outer.coalesced_demand_count_at_dispatch {
                *context.queued_redraw_requested = false;
            }
            context.perf.log("native.atomic_render_skipped", || {
                let mut fields = vec![
                    NativePerfField::str("reason", format!("{reason:?}")),
                    NativePerfField::u64("render_us", render_us),
                    NativePerfField::u64("scene_generation", outer.scene_generation),
                    NativePerfField::u64("cursor_epoch", outer.cursor_epoch),
                ];
                if let Some(accepted_clients) = context.accepted_clients {
                    fields.push(NativePerfField::usize("accepted_clients", accepted_clients));
                }
                if let Some(pending_frame_work) = context.pending_frame_work {
                    fields.push(NativePerfField::bool(
                        "pending_frame_work",
                        pending_frame_work,
                    ));
                }
                fields.push(NativePerfField::str("output_damage", "empty"));
                fields
            });
        }
        crate::native_output::scanout::AtomicFrameRenderOutcome::RetryPresentationState {
            render_us,
        } => {
            context
                .frame_pacing
                .note_predictive_o1_other_safe_abandonment();
            context.frame_pacing.cancel_unsubmitted_render();
            context.render_telemetry.record_skipped(render_us);
            context.frame_scheduler.note_immediate_completion();
            *context.frame_completed = true;
            *context.queued_redraw_requested = true;
            *context.last_acquire_ready_at_ns = None;
            context.presentation_deadline.clear_scheduled_target();
            *context.scheduled_presentation_target = None;
            context
                .perf
                .log("native.atomic_presentation_state_retry", || {
                    vec![
                        NativePerfField::u64("render_us", render_us),
                        NativePerfField::u64("scene_generation", outer.scene_generation),
                        NativePerfField::str("output_damage", "forced-full"),
                    ]
                });
        }
        crate::native_output::scanout::AtomicFrameRenderOutcome::LifecycleFallback {
            fallbacks,
            render_us,
        } => {
            let fallback_count = fallbacks.failed.len();
            for fallback in fallbacks.failed {
                context.server.apply_lifecycle_render_fallback(fallback);
            }
            context
                .frame_pacing
                .note_predictive_o1_other_safe_abandonment();
            context.frame_pacing.cancel_unsubmitted_render();
            context.frame_scheduler.note_immediate_completion();
            *context.frame_completed = true;
            *context.queued_redraw_requested = true;
            *context.last_acquire_ready_at_ns = None;
            context.perf.log("native.atomic_lifecycle_fallback", || {
                vec![
                    NativePerfField::usize("fallbacks", fallback_count),
                    NativePerfField::u64("render_us", render_us),
                    NativePerfField::bool("physical_lifecycle_ledger_changed", false),
                ]
            });
        }
        _ => {
            return Err(io::Error::other(
                "common non-rendered settlement received a rendered or dispatched outcome",
            )
            .into());
        }
    }
    Ok(())
}

pub(super) fn resolve_scene_and_damage<'a>(
    direct: bool,
    width: u32,
    height: u32,
    scene_history: &NativeSceneHistory,
    server: &'a OwnCompositorServer,
    presentation_time: Option<AnimationTime>,
    cursor: (
        Option<NativeClientCursorDamageState>,
        Option<NativeDamageRect>,
    ),
) -> (ResolvedNativeFrameScene<'a>, NativeOutputDamage) {
    let (at, sample_time_source) = presentation_time.map_or_else(
        || {
            AnimationTime::monotonic_now().map_or(
                (
                    AnimationTime::from_nanos(0),
                    oblivion_one::compositor::PresentationSampleTimeSource::ZeroFallback,
                ),
                |at| {
                    (
                        at,
                        oblivion_one::compositor::PresentationSampleTimeSource::MonotonicFallback,
                    )
                },
            )
        },
        |at| {
            (
                at,
                oblivion_one::compositor::PresentationSampleTimeSource::ScheduledTarget,
            )
        },
    );
    let resolved_scene =
        ResolvedNativeFrameScene::from_server_at_with_source(server, at, sample_time_source);
    let output_damage = native_output_damage_for_presented_scene(
        direct,
        width,
        height,
        scene_history,
        &resolved_scene,
        cursor,
    );
    (resolved_scene, output_damage)
}

pub(super) fn replace_ready_scene_and_signature(
    scene_history: &mut NativeSceneHistory,
    resolved_scene: &ResolvedNativeFrameScene<'_>,
    lifecycle: oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot,
    frame_index: u64,
    cursor: (
        Option<NativeClientCursorDamageState>,
        Option<NativeDamageRect>,
    ),
) -> u64 {
    replace_ready_scene(
        scene_history,
        resolved_scene,
        lifecycle,
        frame_index,
        cursor.0,
        cursor.1,
    );
    resolved_scene.scene_identity_signature()
}

pub(super) fn record_compatibility_scene_identity(
    presentation_trace: &mut PresentationTransactionTraceRing,
    scanout: &NativeScanoutBackend,
    transaction_id: Option<OutputTransactionId>,
    frame_id: u64,
    render_generation: u64,
    resolved_scene_signature: u64,
) -> NativeResult<()> {
    let Some(transaction_id) = transaction_id else {
        return Ok(());
    };
    let buffer = scanout.buffer_snapshot();
    let framebuffer_slot = buffer
        .pending
        .or(buffer.current)
        .and_then(|slot| u8::try_from(slot).ok())
        .unwrap_or(0);
    record_composited_scene_identity(
        presentation_trace,
        transaction_id,
        frame_id,
        render_generation,
        resolved_scene_signature,
        0,
        0,
        None,
        framebuffer_slot,
        None,
    )
}

pub(super) fn record_immediate_scene_identity(
    presentation_trace: &mut PresentationTransactionTraceRing,
    transaction_id: Option<OutputTransactionId>,
    frame_id: u64,
    render_generation: u64,
    resolved_scene_signature: u64,
) -> NativeResult<OutputTransactionId> {
    let transaction_id = transaction_id.ok_or_else(|| {
        io::Error::other("immediate compatibility presentation has no transaction")
    })?;
    record_composited_scene_identity(
        presentation_trace,
        transaction_id,
        frame_id,
        render_generation,
        resolved_scene_signature,
        0,
        0,
        None,
        0,
        None,
    )?;
    Ok(transaction_id)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn present_composited_compatibility_frame(
    scanout: &mut NativeScanoutBackend,
    server: &mut OwnCompositorServer,
    output_transactions: &mut OutputTransactionLedger,
    output_generation: u64,
    crtc_id: u32,
    presentation_deadline: &PresentationDeadlinePlanner,
    scheduled_presentation_target: Option<PresentationTarget>,
    scheduler_now: MonotonicTimestampNs,
    predicted_total_cost: Duration,
    pacing_mode: NativeOutputPacingMode,
    render_generation: u64,
    effective_cursor: Option<&AtomicCursorVisualState>,
    cursor_epoch: u64,
    frame_id: u64,
    kms_backend: &KmsBackendSelection,
    scene_history: &mut NativeSceneHistory,
    vrr_policy: VrrPolicy,
) -> NativeResult<(NativePresentResult, Option<OutputTransactionId>)> {
    let compatibility_target = scheduled_presentation_target
        .or_else(|| presentation_deadline.reactive_target(scheduler_now, predicted_total_cost))
        .ok_or_else(|| {
            io::Error::other("compatibility pageflip started without a presentation target")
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
        effective_cursor,
        cursor_epoch,
        frame_id,
        Some(kms_backend),
        |scanout, presentation_mode, content_type| {
            scanout.present(
                kms_backend,
                effective_cursor,
                presentation_mode,
                content_type,
            )
        },
        vrr_policy,
    );
    if result.is_err() {
        scene_history.discard_ready();
    }
    result
}

pub(super) fn native_scene_damage_for_resolved_scene(
    width: u32,
    height: u32,
    previous_scene: &NativeSceneSnapshot,
    resolved_scene: &ResolvedNativeFrameScene<'_>,
    cursor_damage: NativeCursorDamageBounds,
) -> NativeOutputDamage {
    if resolved_scene.workspace_presentation_sample.is_some()
        || resolved_scene.special_workspace_presentation.is_some()
    {
        return NativeOutputDamage::full_output(width, height);
    }
    native_output_damage_for_scene_snapshots(
        width,
        height,
        previous_scene,
        resolved_scene.snapshot_ref(),
        cursor_damage,
    )
}

pub(super) fn native_output_damage_for_resolved_scene(
    direct: bool,
    width: u32,
    height: u32,
    previous_scene: &NativeSceneSnapshot,
    resolved_scene: &ResolvedNativeFrameScene<'_>,
    cursor_damage: NativeCursorDamageBounds,
) -> NativeOutputDamage {
    if direct {
        NativeOutputDamage::full_output(width, height)
    } else {
        native_scene_damage_for_resolved_scene(
            width,
            height,
            previous_scene,
            resolved_scene,
            cursor_damage,
        )
    }
}

pub(super) fn native_output_damage_for_presented_scene(
    direct: bool,
    width: u32,
    height: u32,
    scene_history: &NativeSceneHistory,
    resolved_scene: &ResolvedNativeFrameScene<'_>,
    cursor: (
        Option<NativeClientCursorDamageState>,
        Option<NativeDamageRect>,
    ),
) -> NativeOutputDamage {
    let Some(previous_scene) = scene_history.presented_scene_if_any() else {
        return NativeOutputDamage::full_output(width, height);
    };
    let damage = native_output_damage_for_resolved_scene(
        direct,
        width,
        height,
        previous_scene,
        resolved_scene,
        scene_history.cursor_damage(cursor),
    )
    .union_surface_rects(scene_history.lifecycle_admission_damage(
        &resolved_scene.lifecycle_snapshot,
        width,
        height,
    ));
    if direct {
        damage
    } else {
        let Some(previous_presentation) = scene_history.presented_presentation_if_any() else {
            return damage;
        };
        damage
            .union_surface_rects(
                opacity_damage_for_frame_snapshots(
                    width,
                    height,
                    previous_presentation,
                    &resolved_scene.presentation_snapshot,
                    previous_scene,
                    resolved_scene.snapshot_ref(),
                )
                .rects,
            )
            .union_surface_rects(
                clip_damage_for_frame_snapshots(
                    width,
                    height,
                    previous_presentation,
                    &resolved_scene.presentation_snapshot,
                    previous_scene,
                    resolved_scene.snapshot_ref(),
                )
                .rects,
            )
    }
}

pub(super) fn replace_ready_scene(
    scene_history: &mut NativeSceneHistory,
    resolved_scene: &ResolvedNativeFrameScene<'_>,
    lifecycle: oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot,
    frame_index: u64,
    current_client_cursor_damage: Option<NativeClientCursorDamageState>,
    current_software_cursor_damage: Option<NativeDamageRect>,
) {
    let mut snapshot = NativeFrameSceneSnapshot::from_resolved_frame_scene(
        scene_history.output_id(),
        frame_index,
        resolved_scene,
        scene_history.cursor_damage((current_client_cursor_damage, current_software_cursor_damage)),
    );
    snapshot.lifecycle = lifecycle;
    scene_history.replace_ready(snapshot);
}

pub(super) fn promote_pageflip_and_publish(
    scene_history: &mut NativeSceneHistory,
    token: u64,
    server: &mut OwnCompositorServer,
) -> bool {
    if !scene_history.promote_pageflip(token) {
        return false;
    }
    publish_promoted_frame(scene_history, server);
    true
}

pub(super) fn promote_immediate_and_publish(
    scene_history: &mut NativeSceneHistory,
    server: &mut OwnCompositorServer,
) -> bool {
    if !scene_history.promote_immediate() {
        return false;
    }
    publish_promoted_frame(scene_history, server);
    true
}

pub(super) fn publish_promoted_frame(
    scene_history: &NativeSceneHistory,
    server: &mut OwnCompositorServer,
) {
    let Some(snapshot) = scene_history.presented_snapshot() else {
        return;
    };
    let canonical_root_surface_ids = snapshot
        .scene
        .surfaces
        .iter()
        .map(|surface| surface.visual_root_surface_id)
        .collect::<Vec<_>>();
    server.publish_presented_frame(PresentedFramePublication {
        frame_id: snapshot.frame_id,
        presentation: &snapshot.presentation,
        lifecycle: &snapshot.lifecycle,
        lifecycle_scene: PresentedLifecycleScene::RenderedSceneReplacement {
            canonical_root_surface_ids: &canonical_root_surface_ids,
        },
        canonical_scene: snapshot.canonical_scene_evidence.as_ref(),
        window_exits: &snapshot.window_exit_evidence,
    });
}

pub(super) fn can_queue_worker_primary(
    worker_mode: bool,
    decision: SchedulerDecision,
    pipeline: Option<&OutputPipelineSnapshot>,
    worker: Option<&KmsCommitWorkerHandle>,
) -> bool {
    worker_mode
        && matches!(
            decision,
            SchedulerDecision::Render
                | SchedulerDecision::SubmitReady
                | SchedulerDecision::SubmitReadyLate
        )
        && pipeline.is_some_and(OutputPipelineSnapshot::can_pre_admit_primary)
        && worker.is_some_and(KmsCommitWorkerHandle::admission_available)
}

pub(super) fn worker_cursor_pin(
    atomic_cursor: Option<&NativeAtomicCursor>,
    cursor: Option<&AtomicCursorVisualState>,
) -> NativeResult<Option<CursorFramebufferPin>> {
    match (atomic_cursor, cursor) {
        (Some(native_cursor), Some(state)) if state.framebuffer_id.is_some() => {
            Ok(Some(native_cursor.pin_framebuffer_for(state)?))
        }
        _ => Ok(None),
    }
}

pub(super) fn validation_base_for_submission(
    worker: Option<&KmsCommitWorkerHandle>,
    output_id: OutputId,
    presented_planes: crate::native_output::presentation::plane::PresentedPlaneSnapshot,
    output_generation: u64,
    crtc_id: u32,
) -> Option<KmsValidationBase> {
    worker
        .and_then(|worker| worker.pending_bundle_snapshot(output_generation, crtc_id))
        .filter(|snapshot| match snapshot {
            PendingBundleSnapshot::MutablePreFreeze { .. } => false,
            PendingBundleSnapshot::Frozen(identity) | PendingBundleSnapshot::InFlight(identity) => {
                identity.output_id == output_id
            }
        })
        .map_or_else(
            || {
                Some(KmsValidationBase::Presented {
                    snapshot: presented_planes,
                    output_id,
                    output_generation,
                    crtc_id,
                })
            },
            |snapshot| match snapshot {
                PendingBundleSnapshot::MutablePreFreeze { .. } => None,
                PendingBundleSnapshot::Frozen(identity)
                | PendingBundleSnapshot::InFlight(identity) => {
                    Some(KmsValidationBase::Predecessor(identity))
                }
            },
        )
}

fn planned_cursor_update(
    output_transactions: &OutputTransactionLedger,
    transaction_id: OutputTransactionId,
) -> NativeResult<KmsCursorUpdate> {
    let transaction = output_transactions
        .transaction(transaction_id)
        .ok_or_else(|| io::Error::other("ready transaction disappeared before cursor planning"))?;
    match transaction.descriptor().planes().cursor() {
        CursorPlaneAssignment::Atomic {
            state: Some(state), ..
        } => Ok(KmsCursorUpdate::Set(state.clone())),
        CursorPlaneAssignment::Atomic { state: None, .. } | CursorPlaneAssignment::Disabled => {
            Ok(KmsCursorUpdate::Disable)
        }
        CursorPlaneAssignment::Unchanged => Ok(KmsCursorUpdate::Unchanged),
    }
}

pub(super) struct WorkerPrimarySubmissionContext<'a> {
    atomic_cursor: Option<&'a NativeAtomicCursor>,
    frame_pacing: &'a mut NativeFramePacing,
    frame_scheduler: &'a mut NativeFrameScheduler,
    scene_history: &'a mut NativeSceneHistory,
    perf: &'a NativePerfLogger,
    validation_base: KmsValidationBase,
    cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    primary_cursor_presentation: KmsPrimaryCursorPresentation,
}

pub(super) fn worker_ctx<'a>(
    atomic_cursor: Option<&'a NativeAtomicCursor>,
    frame_pacing: &'a mut NativeFramePacing,
    frame_scheduler: &'a mut NativeFrameScheduler,
    scene_history: &'a mut NativeSceneHistory,
    perf: &'a NativePerfLogger,
    validation_base: KmsValidationBase,
    cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    primary_cursor_presentation: KmsPrimaryCursorPresentation,
) -> WorkerPrimarySubmissionContext<'a> {
    WorkerPrimarySubmissionContext {
        atomic_cursor,
        frame_pacing,
        frame_scheduler,
        scene_history,
        perf,
        validation_base,
        cursor_delivery,
        primary_cursor_presentation,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DirectWorkerQueueResult {
    Queued,
    AdmissionRejected,
}

#[derive(Debug)]
struct DirectWorkerAdmissionGuard {
    transaction_id: OutputTransactionId,
    token: PageFlipToken,
    pacing_ticket: Option<WorkerPacingTicket>,
    transaction_queued: bool,
    arbiter_reserved: bool,
    worker_permit: Option<KmsCommitAdmissionPermit>,
}

impl DirectWorkerAdmissionGuard {
    fn new(
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
        pacing_ticket: Option<WorkerPacingTicket>,
        worker_permit: KmsCommitAdmissionPermit,
    ) -> Self {
        Self {
            transaction_id,
            token,
            pacing_ticket,
            transaction_queued: false,
            arbiter_reserved: false,
            worker_permit: Some(worker_permit),
        }
    }

    fn rollback(
        &mut self,
        frame_pacing: &mut NativeFramePacing,
        atomic_commit_arbiter: &mut AtomicCommitArbiter,
        output_transactions: &mut OutputTransactionLedger,
    ) -> Result<(), String> {
        let mut failures = Vec::new();
        if self.pacing_ticket.is_some()
            && !frame_pacing.cancel_worker_submission(self.pacing_ticket)
        {
            failures.push("pacing reservation identity mismatch".to_string());
        }
        if self.arbiter_reserved
            && atomic_commit_arbiter
                .reject_worker_queued(self.token)
                .is_none()
        {
            failures.push("arbiter rollback identity mismatch".to_string());
        }
        if self.transaction_queued
            && let Err(error) = output_transactions.rollback_queued(self.transaction_id)
        {
            failures.push(format!("transaction rollback failed: {error}"));
        }
        self.worker_permit.take();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }

    fn commit(&mut self) {
        debug_assert!(self.transaction_queued);
        debug_assert!(self.arbiter_reserved);
        debug_assert!(self.worker_permit.is_none());
    }
}

pub(crate) fn validate_direct_worker_pacing(job: &KmsCommitJob) -> NativeResult<()> {
    job.validate_pacing_ownership().map_err(|error| {
        io::Error::other(format!("invalid direct worker pacing payload: {error:?}")).into()
    })
}

#[allow(clippy::too_many_arguments)]
fn quarantine_direct_admission_failure(
    emergency_quarantined_worker_jobs: &mut Vec<KmsCommitJob>,
    direct_fallback_tracker: &mut Option<DirectFallbackTracker>,
    worker: &KmsCommitWorkerHandle,
    guard: DirectWorkerAdmissionGuard,
    job: KmsCommitJob,
    frame_scheduler: &mut NativeFrameScheduler,
    atomic_commit_arbiter: &mut AtomicCommitArbiter,
    scanout: &mut NativeScanoutBackend,
    reason: String,
) -> NativeResult<DirectWorkerQueueResult> {
    drop(guard);
    emergency_quarantined_worker_jobs.push(job);
    worker.mark_admission_fatal();
    scanout.note_direct_fallback_cycles(0);
    *direct_fallback_tracker = None;
    frame_scheduler.abandon_for_session_suspend();
    atomic_commit_arbiter.abandon_for_recovery();
    scanout.suspend_page_flip()?;
    Err(io::Error::other(format!(
        "direct worker admission rollback could not prove cancellation: {reason}"
    ))
    .into())
}

fn settle_failed_direct_worker_transaction(
    scanout: &mut NativeScanoutBackend,
    server: &mut OwnCompositorServer,
    output_transactions: &mut OutputTransactionLedger,
    transaction_id: OutputTransactionId,
    protocol_batch_id: oblivion_one::compositor::CompositorFrameBatchId,
    stage: OutputTransactionFailureStage,
    at: MonotonicTimestampNs,
) -> NativeResult<()> {
    let obligations = output_transactions
        .transaction(transaction_id)
        .ok_or_else(|| io::Error::other("direct worker transaction disappeared"))?
        .descriptor()
        .obligations();
    let callback_owner_leaks = direct_terminal_callback_owner_leaks(
        server,
        transaction_id,
        obligations,
        DirectTerminalCallbackDisposition::Retryable,
    );
    settle_failed_output_transaction(
        output_transactions,
        transaction_id,
        stage,
        at,
        |obligations| {
            if obligations.frame_batch_id() == Some(protocol_batch_id) {
                server.restore_frame_batch_after_render_failure(protocol_batch_id);
            }
            Ok(())
        },
    )?;
    scanout.note_direct_callback_owner_leaks(callback_owner_leaks);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn queue_plane_delta_for_presentation(
    worker: &KmsCommitWorkerHandle,
    server: &mut OwnCompositorServer,
    cursor: &mut NativeAtomicCursor,
    cursor_timing: &mut crate::native_output::presentation::cursor_timing::CursorTimingDomain,
    admitted_at_ns: u64,
    desired: Option<AtomicCursorVisualState>,
    atomic_commit_arbiter: &mut AtomicCommitArbiter,
    output_transactions: &mut OutputTransactionLedger,
    presentation_trace: &mut PresentationTransactionTraceRing,
    cursor_target: PresentationTarget,
    submit_window: Option<KmsSubmitWindow>,
    crtc_id: u32,
    output_generation: u64,
    pacing_mode: NativeOutputPacingMode,
    cursor_epoch: u64,
    validation_base: KmsValidationBase,
    attachable_primary: Option<crate::native_output::kms_worker::AttachablePrimary>,
    cursor_action: crate::native_output::presentation::plane_policy::CursorPlaneAction,
    cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    presentation_mode: OutputPresentationMode,
    content_type: DrmContentType,
    cursor_surface_damage: Option<oblivion_one::compositor::SurfaceDamagePresentation>,
    cursor_reveal: Option<(u64, u64)>,
    cursor_reveal_trace: Option<CursorRevealTraceSnapshot>,
) -> NativeResult<SchedulerDecision> {
    match queue_plane_delta(
        worker,
        server,
        cursor,
        desired,
        atomic_commit_arbiter,
        output_transactions,
        presentation_trace,
        cursor_target,
        submit_window
            .ok_or_else(|| io::Error::other("cursor target has no reachable submit window"))?,
        crtc_id,
        output_generation,
        pacing_mode,
        cursor_epoch,
        validation_base,
        attachable_primary,
        cursor_action,
        cursor_delivery,
        presentation_mode,
        content_type,
        cursor_surface_damage,
        cursor_reveal,
        cursor_reveal_trace,
        None,
    )? {
        WorkerQueueOutcome::CursorQueued { .. } => {
            cursor_timing.observe_preparation(admitted_at_ns, monotonic_now_ns()?);
            Ok(SchedulerDecision::WaitForPageFlip)
        }
        WorkerQueueOutcome::SidecarQueued { .. } => Ok(SchedulerDecision::WaitForPageFlip),
        WorkerQueueOutcome::Unavailable(_) => Ok(SchedulerDecision::Idle),
        WorkerQueueOutcome::Queued { .. } => {
            Err(io::Error::other("cursor worker admission returned a primary queue result").into())
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn present_cursor_for_presentation(
    worker_mode: bool,
    worker: Option<&KmsCommitWorkerHandle>,
    kms_backend: &KmsBackendSelection,
    cursor: &mut NativeAtomicCursor,
    cursor_timing: &mut crate::native_output::presentation::cursor_timing::CursorTimingDomain,
    desired: Option<AtomicCursorVisualState>,
    atomic_commit_arbiter: &mut AtomicCommitArbiter,
    output_transactions: &mut OutputTransactionLedger,
    presentation_trace: &mut PresentationTransactionTraceRing,
    cursor_target: PresentationTarget,
    submit_window: Option<KmsSubmitWindow>,
    crtc_id: u32,
    output_generation: u64,
    pacing_mode: NativeOutputPacingMode,
    cursor_epoch: u64,
    validation_base: KmsValidationBase,
    last_submitted_cursor_epoch: &mut u64,
    cursor_output_arbitration: &mut NativeCursorOutputArbitration,
    frame_scheduler: &mut NativeFrameScheduler,
    pacing_now_ns: u64,
    perf: NativePerfLogger,
    client_cursor_active: bool,
    cursor_render_mode: &mut NativeCursorRenderMode,
    server: &mut OwnCompositorServer,
    effective_cursor: &mut Option<AtomicCursorVisualState>,
    queued_redraw_requested: &mut bool,
    last_client_cursor_damage: &mut Option<NativeClientCursorDamageState>,
    last_software_cursor_damage: &mut Option<NativeDamageRect>,
    current_client_cursor_damage: Option<NativeClientCursorDamageState>,
    current_software_cursor_damage: Option<NativeDamageRect>,
    plane_plan: Option<&RuntimePlanePlan>,
    cursor_reveal_trace: &mut Option<CursorRevealTraceLedger>,
    confirmed_presentation: ConfirmedKmsPresentationState,
) -> NativeResult<Option<SchedulerDecision>> {
    let admitted_at_ns = monotonic_now_ns()?;
    let (presentation_mode, content_type) =
        plane_delta_presentation(confirmed_presentation, output_generation);
    let cursor_surface_damage = desired
        .as_ref()
        .filter(|state| state.visible)
        .and_then(|_| cursor.client_source_key())
        .map(|source_key| {
            let surface_damage = server.capture_surface_damage_presentation_for_surface_commit(
                source_key.surface_id,
                oblivion_one::compositor::SurfaceCommitSequence(source_key.commit_sequence),
            );
            if !surface_damage.is_empty() {
                server.note_client_cursor_surface_sample(true);
            }
            surface_damage
        })
        .filter(|surface_damage| !surface_damage.is_empty());
    if worker_mode {
        let worker = worker.ok_or_else(|| io::Error::other("worker transport has no worker"))?;
        let cursor_delivery = presented_delivery_for_plan(plane_plan, &desired);
        let trace_snapshot = if crate::pointer_debug::cursor_presentation_trace_enabled() {
            let trace_state = desired.clone().unwrap_or_else(|| {
                let mut hidden = cursor.desired().clone();
                hidden.visible = false;
                hidden.framebuffer_id = None;
                hidden
            });
            cursor_reveal_trace_snapshot(
                server,
                &trace_state,
                Some(cursor_epoch),
                Some(cursor.desired_revision()),
                cursor_delivery,
                Some(cursor_source_for_trace(cursor)),
            )
        } else {
            None
        };
        let decision = queue_plane_delta_for_presentation(
            worker,
            server,
            cursor,
            cursor_timing,
            admitted_at_ns,
            desired,
            atomic_commit_arbiter,
            output_transactions,
            presentation_trace,
            cursor_target,
            submit_window,
            crtc_id,
            output_generation,
            pacing_mode,
            cursor_epoch,
            validation_base,
            plane_plan.and_then(|plan| plan.attachable_primary),
            plane_plan.map_or(
                crate::native_output::presentation::plane_policy::CursorPlaneAction::Independent,
                |plan| plan.decision.cursor_action,
            ),
            cursor_delivery,
            presentation_mode,
            content_type,
            cursor_surface_damage,
            server.cursor_reveal_authority().map(|reveal| {
                (
                    reveal.constraint.constraint_id,
                    reveal.constraint.generation,
                )
            }),
            trace_snapshot,
        )?;
        return Ok((decision != SchedulerDecision::Idle).then_some(decision));
    }
    let decision = submit_plane_delta(
        kms_backend,
        cursor,
        cursor_timing,
        admitted_at_ns,
        desired,
        atomic_commit_arbiter,
        output_transactions,
        presentation_trace,
        cursor_target,
        submit_window,
        crtc_id,
        output_generation,
        pacing_mode,
        cursor_epoch,
        cursor_output_arbitration,
        frame_scheduler,
        pacing_now_ns,
        perf,
        client_cursor_active,
        cursor_render_mode,
        effective_cursor,
        queued_redraw_requested,
        last_client_cursor_damage,
        last_software_cursor_damage,
        current_client_cursor_damage,
        current_software_cursor_damage,
        cursor_surface_damage,
        server,
        cursor_reveal_trace,
        presentation_mode,
        content_type,
    )?;
    if decision == SchedulerDecision::WaitForPageFlip {
        *last_submitted_cursor_epoch = cursor_epoch;
    }
    Ok(Some(decision))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn queue_explicit_ready_for_presentation(
    worker: &KmsCommitWorkerHandle,
    kms_backend: &KmsBackendSelection,
    explicit: &mut AtomicEglGbmScanout,
    server: &mut OwnCompositorServer,
    output_transactions: &mut OutputTransactionLedger,
    atomic_commit_arbiter: &mut AtomicCommitArbiter,
    presentation_trace: &mut PresentationTransactionTraceRing,
    transaction_id: OutputTransactionId,
    output_generation: u64,
    crtc_id: u32,
    cursor_update: KmsCursorUpdate,
    cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    primary_cursor_presentation: KmsPrimaryCursorPresentation,
    pacing_ticket: Option<WorkerPacingTicket>,
    test_policy: KmsCommitTestPolicy,
    ready_submit: bool,
    validation_base: KmsValidationBase,
    rendered_scene: Option<&NativeSceneSnapshot>,
) -> NativeResult<WorkerQueueOutcome> {
    let outcome = queue_explicit_composited_frame(
        worker,
        kms_backend,
        explicit,
        server,
        output_transactions,
        atomic_commit_arbiter,
        presentation_trace,
        transaction_id,
        output_generation,
        crtc_id,
        cursor_update,
        cursor_delivery,
        primary_cursor_presentation,
        pacing_ticket,
        test_policy,
        ready_submit,
        validation_base,
        rendered_scene,
    )?;
    match outcome {
        WorkerQueueOutcome::Queued { .. } | WorkerQueueOutcome::Unavailable(_) => Ok(outcome),
        WorkerQueueOutcome::CursorQueued { .. } | WorkerQueueOutcome::SidecarQueued { .. } => Err(
            io::Error::other("composited worker admission returned a cursor queue result").into(),
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExplicitSubmissionTransport {
    Synchronous,
    WorkerQueued,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExplicitReadySubmissionOutcome {
    Submitted {
        token: u64,
        framebuffer_id: u32,
        transaction_id: OutputTransactionId,
        transport: ExplicitSubmissionTransport,
    },
    AdmissionDeferred {
        reason: KmsWorkerAdmissionError,
    },
    VariableRetryRequired {
        owner: OutputFrameIdentitySnapshot,
        rejection: VariableRetryRejection,
    },
    SplitRetryRequired,
    PolicyRetryRequired,
}

pub(super) fn defer_explicit_worker_submission(
    frame_pacing: &mut NativeFramePacing,
    pacing_ticket: Option<WorkerPacingTicket>,
    reason: KmsWorkerAdmissionError,
) -> NativeResult<ExplicitReadySubmissionOutcome> {
    if pacing_ticket.is_some() && !frame_pacing.defer_worker_submission(pacing_ticket) {
        return Err(io::Error::other(
            "deferred explicit worker admission lost its pacing identity",
        )
        .into());
    }
    Ok(ExplicitReadySubmissionOutcome::AdmissionDeferred { reason })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn submit_explicit_ready_for_presentation(
    worker_mode: bool,
    worker: Option<&KmsCommitWorkerHandle>,
    explicit: &mut AtomicEglGbmScanout,
    kms_backend: &KmsBackendSelection,
    server: &mut OwnCompositorServer,
    output_transactions: &mut OutputTransactionLedger,
    atomic_commit_arbiter: &mut AtomicCommitArbiter,
    presentation_trace: &mut PresentationTransactionTraceRing,
    transaction_id: OutputTransactionId,
    output_generation: u64,
    crtc_id: u32,
    context: WorkerPrimarySubmissionContext<'_>,
    ready_submit: bool,
    cursor_reveal_trace: &mut Option<CursorRevealTraceLedger>,
    vrr_policy: VrrPolicy,
) -> NativeResult<ExplicitReadySubmissionOutcome> {
    let epoch = OutputEpochId::new(output_generation)
        .ok_or_else(|| io::Error::other("zero output epoch"))?;
    // Both the immediate post-render path and the previously READY path
    // converge here. Revalidate the immutable batch before either transport
    // acquires KMS ownership; a retry restores its protocol obligations.
    let timing_owner = explicit.swapchain()?.ready_identity()
        .ok_or_else(|| io::Error::other("timing admission missing READY owner"))?;
    if timing_owner.transaction_id != transaction_id {
        return Err(io::Error::other("timing admission READY identity mismatch").into());
    }
    let timing_safe = match timing_owner.reservation {
        FramePresentationReservation::Fixed(target) => {
            server.commit_timing_submission_is_safe_for_batch(
                timing_owner.protocol_batch_id, target.presentation_time, target.clock_generation,
            )
        }
        _ => !server.frame_batch_has_commit_timing_claims(timing_owner.protocol_batch_id),
    };
    if !timing_safe {
        super::cycle::retire_ready_for_presentation_retry(
            explicit, timing_owner, epoch, context.scene_history, context.frame_pacing,
            context.frame_scheduler, server, output_transactions,
            MonotonicTimestampNs::new(monotonic_now_ns()?),
        )?;
        return Ok(ExplicitReadySubmissionOutcome::PolicyRetryRequired);
    }
    // The frame may have become READY before the governor closed. Do not
    // rewrite its immutable timing domain or hand stale VRR state to KMS.
    if (vrr_policy == VrrPolicy::Off || explicit.vrr_cadence_unstable())
        && output_transactions
            .transaction(transaction_id)
            .is_some_and(|record| record.descriptor().presentation_mode().uses_vrr())
    {
        let owner = explicit
            .swapchain()?
            .ready_identity()
            .ok_or_else(|| io::Error::other("policy retry missing READY owner"))?;
        super::cycle::retire_ready_for_presentation_retry(
            explicit,
            owner,
            epoch,
            context.scene_history,
            context.frame_pacing,
            context.frame_scheduler,
            server,
            output_transactions,
            MonotonicTimestampNs::new(monotonic_now_ns()?),
        )?;
        return Ok(ExplicitReadySubmissionOutcome::PolicyRetryRequired);
    }
    if explicit
        .swapchain()?
        .ready_primary_coverage()
        .is_some_and(|coverage| !coverage.is_complete())
        && (!worker_mode || worker.is_none() || !explicit.split_ready_can_submit(epoch))
    {
        let owner = explicit
            .swapchain()?
            .ready_identity()
            .ok_or_else(|| io::Error::other("split retry missing READY owner"))?;
        super::cycle::retire_split_primary_for_retry(
            explicit,
            owner,
            epoch,
            context.scene_history,
            context.frame_pacing,
            context.frame_scheduler,
            server,
            output_transactions,
            MonotonicTimestampNs::new(monotonic_now_ns()?),
        )?;
        return Ok(ExplicitReadySubmissionOutcome::SplitRetryRequired);
    }
    if worker_mode {
        let worker = worker.ok_or_else(|| io::Error::other("worker transport has no worker"))?;
        let frozen_cursor_plan = explicit
            .swapchain()?
            .ready_cursor_plan()
            .ok_or_else(|| io::Error::other("ready explicit frame has no frozen cursor plan"))?;
        let frozen_cursor_delivery = frozen_cursor_plan.delivery;
        let frozen_primary_cursor_presentation =
            kms_primary_cursor_presentation(frozen_cursor_plan.primary_presentation);
        let cursor_update = planned_cursor_update(output_transactions, transaction_id)?;
        let pacing_ticket = context
            .frame_pacing
            .reserve_worker_submission(ready_submit)
            .map_err(io::Error::other)?;
        let test_only = match frozen_cursor_plan.cursor_test_policy {
            FrozenCursorTestPolicy::Required => KmsTestOnlyPolicy::Required,
            FrozenCursorTestPolicy::Skip => KmsTestOnlyPolicy::Skip,
        };
        let primary_test_only =
            output_transactions
                .transaction(transaction_id)
                .is_some_and(|transaction| {
                    let descriptor = transaction.descriptor();
                    descriptor.presentation_mode() != OutputPresentationMode::Vsync
                        && descriptor
                            .presentation_validation_key()
                            .map(|key| !explicit.presentation_validation_is_accepted(key))
                            .unwrap_or(true)
                });
        let result = match queue_explicit_ready_for_presentation(
            worker,
            kms_backend,
            explicit,
            server,
            output_transactions,
            atomic_commit_arbiter,
            presentation_trace,
            transaction_id,
            output_generation,
            crtc_id,
            cursor_update,
            frozen_cursor_delivery,
            frozen_primary_cursor_presentation,
            pacing_ticket,
            KmsCommitTestPolicy {
                primary: if primary_test_only {
                    KmsTestOnlyPolicy::Required
                } else {
                    KmsTestOnlyPolicy::Skip
                },
                cursor: test_only,
            },
            ready_submit,
            context.validation_base,
            context.scene_history.ready_scene(),
        ) {
            Ok(WorkerQueueOutcome::Queued {
                transaction_id,
                token,
                framebuffer_id,
            }) => ExplicitReadySubmissionOutcome::Submitted {
                token: token.get(),
                framebuffer_id: framebuffer_id.get(),
                transaction_id,
                transport: ExplicitSubmissionTransport::WorkerQueued,
            },
            Ok(WorkerQueueOutcome::Unavailable(reason)) => {
                return defer_explicit_worker_submission(
                    context.frame_pacing,
                    pacing_ticket,
                    reason,
                );
            }
            Ok(
                WorkerQueueOutcome::CursorQueued { .. } | WorkerQueueOutcome::SidecarQueued { .. },
            ) => {
                if pacing_ticket.is_some()
                    && !context.frame_pacing.cancel_worker_submission(pacing_ticket)
                {
                    return Err(io::Error::other(
                        "unexpected explicit worker queue result left pacing ownership",
                    )
                    .into());
                }
                return Err(io::Error::other(
                    "composited worker admission returned a cursor queue result",
                )
                .into());
            }
            Err(error) => {
                if pacing_ticket.is_some()
                    && !context.frame_pacing.cancel_worker_submission(pacing_ticket)
                {
                    return Err(io::Error::other(
                        "failed explicit worker submission pacing identity mismatch",
                    )
                    .into());
                }
                return Err(error);
            }
        };
        return Ok(result);
    }
    let trace_snapshot = explicit.swapchain()?.ready_cursor_trace_reveal();
    let submit_started_at_ns = presentation_trace
        .enabled()
        .then(monotonic_now_ns)
        .and_then(Result::ok);
    if let Some(timestamp_ns) = submit_started_at_ns {
        presentation_trace.push(PresentationTransactionEvent::KmsSubmitStarted {
            transaction_id,
            timestamp_ns,
        });
    }
    let (token, framebuffer_id, transaction_id) =
        match explicit.submit_ready_frame(kms_backend, server, output_transactions, vrr_policy)? {
            AtomicReadySubmissionOutcome::Submitted {
                token,
                framebuffer_id,
                transaction_id,
            } => (token, framebuffer_id, transaction_id),
            AtomicReadySubmissionOutcome::VariableRetryRequired { owner, rejection } => {
                let output_epoch = OutputEpochId::new(output_generation)
                    .ok_or_else(|| io::Error::other("Variable retry has no output epoch"))?;
                super::cycle::terminalize_suspended_frame_for_variable_retry(
                    explicit.swapchain_mut()?,
                    owner,
                    output_epoch,
                    context.scene_history,
                    context.frame_pacing,
                    context.frame_scheduler,
                    server,
                    output_transactions,
                    MonotonicTimestampNs::new(monotonic_now_ns()?),
                    rejection,
                    context.perf,
                )?;
                return Ok(ExplicitReadySubmissionOutcome::VariableRetryRequired {
                    owner,
                    rejection,
                });
            }
        };
    if let Some(snapshot) = trace_snapshot
        && let Some(ledger) = cursor_reveal_trace.as_mut()
        && let Some(token) = PageFlipToken::new(token)
    {
        ledger.bind(
            CursorRevealPhysicalIdentity {
                output_id: output_transactions.output_id(),
                output_generation,
                crtc_id,
                token,
            },
            snapshot,
        );
    }
    Ok(ExplicitReadySubmissionOutcome::Submitted {
        token,
        framebuffer_id,
        transaction_id,
        transport: ExplicitSubmissionTransport::Synchronous,
    })
}

fn kms_primary_cursor_presentation(
    presentation: FrozenPrimaryCursorPresentation,
) -> KmsPrimaryCursorPresentation {
    match presentation {
        FrozenPrimaryCursorPresentation::Preserve => KmsPrimaryCursorPresentation::Preserve,
        FrozenPrimaryCursorPresentation::Promote(state) => {
            KmsPrimaryCursorPresentation::Promote(state)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn queue_compatibility_for_presentation(
    worker: &KmsCommitWorkerHandle,
    scanout: &mut NativeScanoutBackend,
    kms_backend: &KmsBackendSelection,
    server: &mut OwnCompositorServer,
    output_transactions: &mut OutputTransactionLedger,
    atomic_commit_arbiter: &mut AtomicCommitArbiter,
    presentation_trace: &mut PresentationTransactionTraceRing,
    output_generation: u64,
    crtc_id: u32,
    target: PresentationTarget,
    submit_window: KmsSubmitWindow,
    pacing_mode: NativeOutputPacingMode,
    render_generation: u64,
    cursor: Option<&AtomicCursorVisualState>,
    cursor_source: Option<CursorSource>,
    cursor_revision: Option<CursorRevision>,
    cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    primary_cursor_presentation: KmsPrimaryCursorPresentation,
    cursor_pin: Option<CursorFramebufferPin>,
    cursor_capability_key: Option<
        crate::native_output::presentation::plane_policy::CursorCapabilityKey,
    >,
    pacing_ticket: Option<WorkerPacingTicket>,
    test_policy: KmsCommitTestPolicy,
    cursor_epoch: u64,
    validation_base: KmsValidationBase,
    vrr_policy: VrrPolicy,
) -> NativeResult<Option<(NativePresentResult, Option<OutputTransactionId>)>> {
    let trace_snapshot =
        if let KmsPrimaryCursorPresentation::Promote(state) = primary_cursor_presentation {
            cursor_reveal_trace_snapshot_from_presented(server, state, Some(cursor_epoch))
        } else {
            cursor.and_then(|state| {
                cursor_reveal_trace_snapshot(
                    server,
                    state,
                    Some(cursor_epoch),
                    cursor_revision,
                    cursor_delivery,
                    cursor_source,
                )
            })
        };
    match super::kms_worker::queue_atomic_compatibility_frame(
        worker,
        scanout,
        kms_backend,
        server,
        output_transactions,
        atomic_commit_arbiter,
        presentation_trace,
        output_generation,
        crtc_id,
        target,
        submit_window,
        pacing_mode,
        render_generation,
        cursor,
        cursor_revision,
        cursor_delivery,
        primary_cursor_presentation,
        cursor_pin,
        cursor_capability_key,
        pacing_ticket,
        test_policy,
        cursor_epoch,
        validation_base,
        trace_snapshot,
        vrr_policy,
    )? {
        WorkerQueueOutcome::Queued {
            transaction_id,
            token,
            framebuffer_id,
        } => Ok(Some((
            NativePresentResult::AsyncSubmitted {
                token: token.get(),
                framebuffer_id: framebuffer_id.get(),
                transaction_id: Some(transaction_id),
            },
            None,
        ))),
        WorkerQueueOutcome::Unavailable(_) => Ok(None),
        WorkerQueueOutcome::CursorQueued { .. } | WorkerQueueOutcome::SidecarQueued { .. } => Err(
            io::Error::other("compatibility worker admission returned a cursor queue result")
                .into(),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_direct_worker_queued(
    worker: &KmsCommitWorkerHandle,
    scanout: &mut NativeScanoutBackend,
    emergency_quarantined_worker_jobs: &mut Vec<KmsCommitJob>,
    direct_fallback_tracker: &mut Option<DirectFallbackTracker>,
    server: &mut OwnCompositorServer,
    output_transactions: &mut OutputTransactionLedger,
    atomic_commit_arbiter: &mut AtomicCommitArbiter,
    presentation_trace: &mut PresentationTransactionTraceRing,
    _cursor_output_arbitration: &mut NativeCursorOutputArbitration,
    effective_cursor: Option<&AtomicCursorVisualState>,
    cursor_revision: Option<CursorRevision>,
    context: WorkerPrimarySubmissionContext<'_>,
    trace_snapshot: Option<CursorRevealTraceSnapshot>,
    output_generation: u64,
    crtc_id: u32,
    scene_generation: u64,
    _cursor_epoch: u64,
    last_rendered_scene_generation: &mut u64,
    _last_submitted_cursor_epoch: &mut u64,
    frame_index: &mut u64,
    frame_submitted: &mut bool,
    transaction_id: OutputTransactionId,
    token: u64,
    framebuffer_id: u32,
    presentation_timing: crate::native_output::presentation::kms_timing::KmsPresentationTiming,
    mut direct_lease: DirectPrimaryLease,
    admission: KmsCommitAdmissionPermit,
    test_policy: KmsCommitTestPolicy,
) -> NativeResult<DirectWorkerQueueResult> {
    let commit_token = PageFlipToken::new(token)
        .ok_or_else(|| io::Error::other("Direct Atomic worker token is zero"))?;
    let direct_surface_id = direct_lease.surface_id();
    let direct_framebuffer_id = direct_lease.framebuffer_id();
    let direct_candidate_key = direct_lease.key();
    let kind = AtomicCommitKind::DirectPrimary {
        transaction_id,
        direct_token: commit_token,
        framebuffer_id,
    };
    let queued_at_ns = monotonic_now_ns()?;
    let (protocol_batch_id, reservation) = {
        let transaction = output_transactions
            .transaction(transaction_id)
            .ok_or_else(|| io::Error::other("direct worker transaction disappeared"))?;
        match transaction.descriptor().content() {
            OutputTransactionContent::Direct { .. } => {}
            _ => return Err(io::Error::other("direct worker transaction is not direct").into()),
        }
        (
            transaction
                .descriptor()
                .obligations()
                .frame_batch_id()
                .ok_or_else(|| io::Error::other("direct worker transaction has no frame batch"))?,
            transaction.descriptor().reservation(),
        )
    };
    let mut owners = KmsBundleOwners::for_transaction(
        kind,
        std::sync::Arc::new(
            output_transactions
                .transaction(transaction_id)
                .ok_or_else(|| io::Error::other("direct worker transaction disappeared"))?
                .descriptor()
                .clone(),
        ),
        cursor_revision,
        context
            .atomic_cursor
            .and_then(|cursor| effective_cursor.and_then(|state| cursor.capability_key_for(state))),
    )
    .map_err(|error| io::Error::other(format!("invalid direct cursor owner: {error:?}")))?;
    owners.set_cursor_trace_reveal(trace_snapshot);
    let mut job = KmsCommitJob {
        primary_coverage: Default::default(),
        primary_geometry: direct_lease.validation_key().primary_geometry,
        bundle_id:
            crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(
                commit_token,
            ),
        owners,
        output_id: output_transactions.output_id(),
        transaction_id,
        token: commit_token,
        output_epoch: crate::native_output::OutputEpochId::new(output_generation)
            .expect("KMS output epoch is nonzero"),
        crtc_id,
        kind,
        reservation,
        presentation_timing,
        validation_base: context.validation_base,
        queued_at: MonotonicTimestampNs::new(queued_at_ns),
        primary: KmsPrimaryUpdate::Framebuffer {
            framebuffer: FramebufferId::new(framebuffer_id)
                .ok_or_else(|| io::Error::other("Direct worker framebuffer ID is zero"))?,
            in_fence: direct_lease.take_acquire_fence(),
            request_out_fence: true,
        },
        cursor: effective_cursor.map_or(KmsCursorUpdate::Unchanged, |state| {
            KmsCursorUpdate::Set(state.clone())
        }),
        cursor_delivery: context.cursor_delivery,
        primary_cursor_presentation: context.primary_cursor_presentation,
        cursor_pin: worker_cursor_pin(context.atomic_cursor, effective_cursor)?,
        direct_primary_lease: Some(direct_lease),
        overlay: scanout.overlay_detach_for_direct(),
        fence_completion_prediction_ns: None,
        test_only_duration_ns: None,
        pacing_ticket: None,
        test_policy,
        ready_submit: false,
    };
    debug_assert!(job.direct_primary_lease.is_some());
    debug_assert!(matches!(job.kind, AtomicCommitKind::DirectPrimary { .. }));
    let descriptor = output_transactions
        .transaction(transaction_id)
        .ok_or_else(|| io::Error::other("direct worker transaction disappeared"))?;
    if let Err(error) = job.validate_against(descriptor.descriptor()) {
        settle_failed_direct_worker_transaction(
            scanout,
            server,
            output_transactions,
            transaction_id,
            protocol_batch_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(queued_at_ns),
        )?;
        drop(job);
        return Err(io::Error::other(format!("invalid direct worker payload: {error:?}")).into());
    }
    let pacing_ticket = context
        .frame_pacing
        .reserve_worker_submission(false)
        .map_err(io::Error::other)?;
    job.pacing_ticket = pacing_ticket;
    let mut guard =
        DirectWorkerAdmissionGuard::new(transaction_id, commit_token, pacing_ticket, admission);
    if let Err(error) = validate_direct_worker_pacing(&job) {
        let rollback = guard.rollback(
            context.frame_pacing,
            atomic_commit_arbiter,
            output_transactions,
        );
        if let Err(reason) = rollback {
            return quarantine_direct_admission_failure(
                emergency_quarantined_worker_jobs,
                direct_fallback_tracker,
                worker,
                guard,
                job,
                context.frame_scheduler,
                atomic_commit_arbiter,
                scanout,
                reason,
            );
        }
        if let Err(settle_error) = settle_failed_direct_worker_transaction(
            scanout,
            server,
            output_transactions,
            transaction_id,
            protocol_batch_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(queued_at_ns),
        ) {
            emergency_quarantined_worker_jobs.push(job);
            return Err(settle_error);
        }
        drop(job);
        return Err(error);
    }
    if let Err(error) = output_transactions.mark_queued(
        transaction_id,
        output_generation,
        MonotonicTimestampNs::new(queued_at_ns),
    ) {
        let rollback = guard.rollback(
            context.frame_pacing,
            atomic_commit_arbiter,
            output_transactions,
        );
        if let Err(reason) = rollback {
            return quarantine_direct_admission_failure(
                emergency_quarantined_worker_jobs,
                direct_fallback_tracker,
                worker,
                guard,
                job,
                context.frame_scheduler,
                atomic_commit_arbiter,
                scanout,
                reason,
            );
        }
        settle_failed_direct_worker_transaction(
            scanout,
            server,
            output_transactions,
            transaction_id,
            protocol_batch_id,
            OutputTransactionFailureStage::KmsSubmit,
            MonotonicTimestampNs::new(queued_at_ns),
        )?;
        drop(job);
        return Err(io::Error::other(error).into());
    }
    guard.transaction_queued = true;
    if let Err(error) = atomic_commit_arbiter.reserve_worker_queued(
        commit_token,
        output_generation,
        crtc_id,
        kind,
        queued_at_ns,
    ) {
        let rollback = guard.rollback(
            context.frame_pacing,
            atomic_commit_arbiter,
            output_transactions,
        );
        if let Err(reason) = rollback {
            return quarantine_direct_admission_failure(
                emergency_quarantined_worker_jobs,
                direct_fallback_tracker,
                worker,
                guard,
                job,
                context.frame_scheduler,
                atomic_commit_arbiter,
                scanout,
                reason,
            );
        }
        settle_failed_direct_worker_transaction(
            scanout,
            server,
            output_transactions,
            transaction_id,
            protocol_batch_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(monotonic_now_ns()?),
        )?;
        drop(job);
        return Err(io::Error::other(error).into());
    }
    guard.arbiter_reserved = true;
    let admission = guard
        .worker_permit
        .take()
        .expect("direct worker admission permit was just retained");
    if let Err(error) = admission.enqueue(job) {
        let failure = error.failure;
        let returned_job = error.job;
        let invalid_payload = match failure {
            KmsCommitEnqueueFailure::Admission(reason) => {
                scanout.note_direct_worker_admission_rejected(matches!(
                    reason,
                    KmsWorkerAdmissionError::QueueFull
                ));
                None
            }
            KmsCommitEnqueueFailure::InvalidPayload(reason) => Some(reason),
        };
        let rollback = guard.rollback(
            context.frame_pacing,
            atomic_commit_arbiter,
            output_transactions,
        );
        if let Err(reason) = rollback {
            let reason = if let Some(payload) = invalid_payload {
                format!("{reason}; invalid executable KMS payload: {payload:?}")
            } else {
                reason
            };
            return quarantine_direct_admission_failure(
                emergency_quarantined_worker_jobs,
                direct_fallback_tracker,
                worker,
                guard,
                returned_job,
                context.frame_scheduler,
                atomic_commit_arbiter,
                scanout,
                reason,
            );
        }
        if let Err(settle_error) = settle_failed_direct_worker_transaction(
            scanout,
            server,
            output_transactions,
            transaction_id,
            protocol_batch_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(monotonic_now_ns()?),
        ) {
            if let Some(payload) = invalid_payload {
                return Err(io::Error::other(format!(
                    "invalid direct worker executable payload: {payload:?}; settlement failed: {settle_error:?}"
                ))
                .into());
            }
            return Err(settle_error);
        }
        drop(returned_job);
        if let Some(payload) = invalid_payload {
            return Err(io::Error::other(format!(
                "invalid direct worker executable payload: {payload:?}"
            ))
            .into());
        }
        return Ok(DirectWorkerQueueResult::AdmissionRejected);
    }
    guard.commit();
    presentation_trace.push(PresentationTransactionEvent::DirectIdentity {
        transaction_id,
        timestamp_ns: queued_at_ns,
        surface_id: direct_surface_id,
        framebuffer_id: direct_framebuffer_id,
        content_epoch: direct_candidate_key.content.content_epoch.get(),
        candidate_key: direct_candidate_key,
        submission_token: token,
        pageflip_token: token,
    });
    presentation_trace.push(PresentationTransactionEvent::WorkerQueued {
        transaction_id,
        timestamp_ns: queued_at_ns,
    });
    *last_rendered_scene_generation = scene_generation;
    *frame_index = frame_index.saturating_add(1);
    *frame_submitted = true;
    Ok(DirectWorkerQueueResult::Queued)
}

pub(super) fn worker_cursor_queue_available(
    worker_mode: bool,
    worker: Option<&KmsCommitWorkerHandle>,
    arbiter: &AtomicCommitArbiter,
    attachable_primary: Option<crate::native_output::kms_worker::AttachablePrimary>,
) -> bool {
    worker_mode
        && worker.is_some_and(|worker| {
            attachable_primary.is_some()
                || (arbiter.kernel_commit_submitted()
                    && arbiter.worker_slot_available()
                    && arbiter
                        .kernel_submitted_kind()
                        .is_some_and(|kind| !matches!(kind, AtomicCommitKind::PlaneDelta { .. }))
                    && worker.admission_available())
        })
}
