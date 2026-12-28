//! Main-thread adapter for the submit-only Atomic KMS worker.
//!
//! This module is intentionally small: worker results are transported here,
//! while ledger settlement, DRM event reading, and physical scanout promotion
//! remain owned by the compositor thread.

use std::sync::Arc;

use super::super::kms_worker::{
    CursorSidecarReturnReason, KmsBundleOwners, KmsCommitJob, KmsCommitTestPolicy,
    KmsCommitWorkerHandle, KmsCursorUpdate, KmsPrimaryCursorPresentation, KmsPrimaryUpdate,
    KmsSubmittedOwnership, KmsTestOnlyPolicy, KmsValidationBase, KmsWorkerAdmissionError,
    KmsWorkerEvent, KmsWorkerFatalJob, ValidationBaseInvalidationReason,
};
pub(super) use super::kms_worker_teardown::{
    retain_complete_submitted_ownership, retain_uncertain_job_with_suspension,
    retire_stale_submitted_completion,
};
pub(super) use super::plane_cycle::{WorkerQueueOutcome, queue_plane_delta};
use super::presentation_transactions::{
    build_compatibility_transaction, discard_presentation_feedback_obligation,
    rebind_cursor_presentation_feedback_to_frozen_sidecar, settle_failed_output_transaction,
    settle_forced_shutdown_transaction_if_safe, settle_returned_cursor_sidecar,
};
use super::*;

#[derive(Clone, Copy)]
pub(super) struct WorkerTimingJournalSample {
    pub(super) queue_residency_ns: u64,
    pub(super) ioctl_duration_ns: u64,
    pub(super) pre_submit_duration_ns: u64,
    pub(super) dispatch_duration_ns: u64,
    pub(super) submit_wake_lateness_ns: Option<u64>,
    pub(super) submission_budget_ns: Option<u64>,
}

pub(super) fn record_composited_primary_worker_timing(
    journal: &mut AdaptiveRenderJournal,
    kind: AtomicCommitKind,
    sample: WorkerTimingJournalSample,
) {
    if !matches!(kind, AtomicCommitKind::CompositedPrimary { .. }) {
        return;
    }
    journal.record_worker_queue_residency(sample.queue_residency_ns);
    journal.record_atomic_submit(sample.ioctl_duration_ns);
    journal.record_worker_service(sample.pre_submit_duration_ns, sample.dispatch_duration_ns);
    if let Some(lateness_ns) = sample.submit_wake_lateness_ns {
        journal.record_fixed_timed_wake(lateness_ns);
    }
    if let Some(budget_ns) = sample.submission_budget_ns {
        journal.record_fixed_submission_budget(budget_ns);
    }
}
use crate::native_output::presentation::kms_timing::KmsPresentationTiming;
use crate::native_output::presentation::plane::CursorRevision;
use crate::native_output::presentation::transaction::FramePresentationReservation;
use crate::native_output::scanout::AtomicEglGbmScanout;
use oblivion_one::native::kms::{AtomicKmsError, FramebufferId, PageFlipToken};

#[path = "direct_rejection.rs"]
mod direct_rejection;
#[allow(unused_imports)]
pub(super) use direct_rejection::{WorkerRejectionKind, direct_rejection_policy};
mod rejection;
pub(super) use rejection::{
    DroppedQueuedWorkerJobTelemetry, drop_queued_worker_job_with_reason_parts,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FatalWorkerJobDisposition {
    Fail,
    #[allow(dead_code)]
    Drop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UncertainJobRetention {
    Suspended,
    EmergencyQuarantined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ValidationBaseInvalidationDisposition {
    Replan,
    Quarantine,
}

pub(super) const fn validation_base_invalidation_disposition(
    session_permits_output: bool,
    shutting_down: bool,
    current_generation: u64,
    job_generation: u64,
    reason: ValidationBaseInvalidationReason,
) -> ValidationBaseInvalidationDisposition {
    if session_permits_output
        && !shutting_down
        && current_generation == job_generation
        && !matches!(reason, ValidationBaseInvalidationReason::GenerationChanged)
    {
        ValidationBaseInvalidationDisposition::Replan
    } else {
        ValidationBaseInvalidationDisposition::Quarantine
    }
}

pub(super) trait FatalWorkerJobHandler {
    fn retain_uncertain_worker_job(
        &mut self,
        job: KmsCommitJob,
    ) -> NativeResult<UncertainJobRetention>;
    fn fail_known_worker_job(&mut self, job: KmsCommitJob) -> NativeResult<()>;
    fn drop_known_worker_job(&mut self, job: KmsCommitJob) -> NativeResult<()>;
}

/// Bind a worker-frozen cursor sidecar while both transactions are still
/// eligible for ordinary pre-submit ownership changes.
///
/// The worker result is the first point at which the physical cursor owner is
/// final.  Keep this operation immediately before the Submitted transitions;
/// once those transitions are accepted, cursor presentation ownership is
/// immutable.
pub(crate) fn prepare_frozen_cursor_presentation_for_submission(
    server: &mut OwnCompositorServer,
    output_transactions: &mut OutputTransactionLedger,
    primary_transaction_id: OutputTransactionId,
    sidecar_transaction_id: OutputTransactionId,
    output_generation: u64,
    queued_at: MonotonicTimestampNs,
) -> NativeResult<()> {
    debug_assert!(
        output_transactions
            .transaction(primary_transaction_id)
            .is_some_and(|record| matches!(record.state(), OutputTransactionState::Queued { .. }))
    );
    output_transactions
        .mark_queued(sidecar_transaction_id, output_generation, queued_at)
        .map_err(io::Error::other)?;
    debug_assert!(
        output_transactions
            .transaction(primary_transaction_id)
            .is_some_and(|record| matches!(record.state(), OutputTransactionState::Queued { .. }))
    );
    debug_assert!(
        output_transactions
            .transaction(sidecar_transaction_id)
            .is_some_and(|record| matches!(record.state(), OutputTransactionState::Queued { .. }))
    );
    let primary_key = output_transactions
        .transaction(primary_transaction_id)
        .and_then(|record| record.descriptor().client_cursor_presentation_key());
    let sidecar_key = output_transactions
        .transaction(sidecar_transaction_id)
        .and_then(|record| record.descriptor().client_cursor_presentation_key());
    let primary_batch_id = output_transactions
        .transaction(primary_transaction_id)
        .and_then(|record| {
            record
                .descriptor()
                .obligations()
                .presentation_feedback_batch_id()
        });
    let sidecar_batch_id = output_transactions
        .transaction(sidecar_transaction_id)
        .and_then(|record| {
            record
                .descriptor()
                .obligations()
                .presentation_feedback_batch_id()
        });
    rebind_cursor_presentation_feedback_to_frozen_sidecar(
        server,
        output_transactions,
        primary_transaction_id,
        sidecar_transaction_id,
    )?;
    debug_assert!(
        output_transactions
            .transaction(primary_transaction_id)
            .is_some_and(|record| matches!(record.state(), OutputTransactionState::Queued { .. }))
    );
    debug_assert!(
        output_transactions
            .transaction(sidecar_transaction_id)
            .is_some_and(|record| matches!(record.state(), OutputTransactionState::Queued { .. }))
    );
    debug_assert!(
        output_transactions
            .transaction(primary_transaction_id)
            .is_some_and(|record| {
                record
                    .descriptor()
                    .obligations()
                    .presentation_feedback_batch_id()
                    .is_none()
            })
    );
    if primary_key == sidecar_key {
        debug_assert!(sidecar_batch_id.is_none());
        if let Some(batch_id) = primary_batch_id {
            debug_assert_eq!(
                output_transactions.presentation_feedback_owner(batch_id),
                Some(sidecar_transaction_id)
            );
        }
    } else {
        if let Some(batch_id) = primary_batch_id {
            debug_assert_eq!(
                output_transactions.presentation_feedback_owner(batch_id),
                None
            );
        }
        if let Some(batch_id) = sidecar_batch_id {
            debug_assert_eq!(
                output_transactions.presentation_feedback_owner(batch_id),
                Some(sidecar_transaction_id)
            );
        }
    }
    Ok(())
}

pub(super) fn handle_fatal_worker_jobs(
    fatal_jobs: impl IntoIterator<Item = KmsWorkerFatalJob>,
    handler: &mut impl FatalWorkerJobHandler,
    known_job_disposition: FatalWorkerJobDisposition,
) -> NativeResult<Vec<UncertainJobRetention>> {
    let mut retentions = Vec::new();
    for fatal_job in fatal_jobs {
        if fatal_job.uncertain_submit {
            retentions.push(handler.retain_uncertain_worker_job(fatal_job.job)?);
        } else {
            match known_job_disposition {
                FatalWorkerJobDisposition::Fail => handler.fail_known_worker_job(fatal_job.job)?,
                FatalWorkerJobDisposition::Drop => handler.drop_known_worker_job(fatal_job.job)?,
            }
        }
    }
    Ok(retentions)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn queue_explicit_composited_frame(
    worker: &KmsCommitWorkerHandle,
    _kms_backend: &KmsBackendSelection,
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
    _rendered_scene: Option<&NativeSceneSnapshot>,
) -> NativeResult<WorkerQueueOutcome> {
    let primary_geometry = if oblivion_one::compositor::direct_geometry_enabled() {
        let (width, height) = explicit.dimensions();
        Some(oblivion_one::native::kms::AtomicPlaneGeometry::fullscreen(width, height)
            .map_err(io::Error::other)?)
    } else { None };
    let slot = explicit
        .swapchain()?
        .ready_slot()
        .ok_or_else(|| io::Error::other("worker composited queue has no ready slot"))?;
    let framebuffer = explicit.framebuffer(slot)?;
    let transaction = output_transactions
        .transaction(transaction_id)
        .ok_or_else(|| io::Error::other("worker composited queue transaction is missing"))?;
    let frame_id = match transaction.descriptor().content() {
        OutputTransactionContent::Composited { frame_id, .. } => frame_id,
        _ => {
            return Err(io::Error::other(
                "worker composited queue received non-composited transaction",
            )
            .into());
        }
    };
    let ready_identity = explicit
        .swapchain()?
        .ready_identity()
        .ok_or_else(|| io::Error::other("worker composited queue has no ready identity"))?;
    if ready_identity.transaction_id != transaction_id {
        return Err(
            io::Error::other("worker ready identity belongs to another transaction").into(),
        );
    }
    let reservation = ready_identity.reservation;
    let presentation_timing = explicit
        .swapchain()?
        .ready_presentation_timing()
        .ok_or_else(|| io::Error::other("worker composited queue has no ready KMS timing"))?;
    match (reservation, presentation_timing) {
        (FramePresentationReservation::Fixed(_), KmsPresentationTiming::Fixed(_))
        | (FramePresentationReservation::Variable(_), KmsPresentationTiming::Variable { .. }) => {}
        (
            FramePresentationReservation::DeferredO1(_)
            | FramePresentationReservation::DeferredVrr(_),
            _,
        ) => {
            return Err(io::Error::other(
                "deferred O1 transaction must be bound before KMS submission",
            )
            .into());
        }
        _ => {
            return Err(
                io::Error::other("ready reservation and KMS timing domains disagree").into(),
            );
        }
    }
    let token = PageFlipToken::new(allocate_native_page_flip_token())
        .expect("allocated native pageflip token is nonzero");
    let kind = AtomicCommitKind::CompositedPrimary {
        transaction_id,
        frame_id,
        framebuffer_id: framebuffer.get(),
    };
    let permit = match worker.try_reserve_admission(kind) {
        Ok(permit) => permit,
        Err(error) => return Ok(WorkerQueueOutcome::Unavailable(error)),
    };
    // Async presentation already waits for render readiness in the reactor.
    // For explicit synchronous scanout, give the GPU the target before
    // transferring the fence, while preserving early kernel submission.
    if !transaction.descriptor().presentation_mode().is_async() {
        explicit.hint_ready_worker_fence(monotonic_now_ns()?);
    }
    let queued_at_ns = monotonic_now_ns()?;
    let fence_completion_prediction_ns = if !transaction.descriptor().presentation_mode().is_async() {
        explicit.predict_ready_fence_completion(queued_at_ns)
    } else { None };
    let frozen_cursor_owner_metadata = explicit
        .swapchain()?
        .ready_cursor_plane_owner()
        .map(|owner| (owner.revision, owner.capability_key));
    let primary_coverage = explicit.swapchain()?.ready_primary_coverage()
        .ok_or_else(|| io::Error::other("READY frame has no primary coverage evidence"))?.clone();
    let in_fence_and_owner = explicit
        .swapchain_mut()?
        .take_ready_for_worker(token, MonotonicTimestampNs::new(queued_at_ns))?;
    let (in_fence, frozen_cursor_owner) = in_fence_and_owner;
    let overlay_plan = explicit.swapchain_mut()?.take_worker_queued_overlay_plan(token);
    let frozen_cursor_trace_reveal = explicit.swapchain()?.worker_queued_cursor_trace_reveal();
    if let Err(error) = output_transactions.mark_queued(
        transaction_id,
        output_generation,
        MonotonicTimestampNs::new(queued_at_ns),
    ) {
        explicit.fail_worker_submission(token)?;
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(queued_at_ns),
            |obligations| {
                if let Some(batch_id) = obligations.frame_batch_id() {
                    server
                        .discard_frame_batch(batch_id, FrameBatchDiscardReason::FatalOutputFailure);
                }
                Ok(())
            },
        )?;
        return Err(io::Error::other(error).into());
    }
    if let Err(error) = atomic_commit_arbiter.reserve_worker_queued(
        token,
        output_generation,
        crtc_id,
        kind,
        queued_at_ns,
    ) {
        explicit.fail_worker_submission(token)?;
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(monotonic_now_ns()?),
            |obligations| {
                if let Some(batch_id) = obligations.frame_batch_id() {
                    server
                        .discard_frame_batch(batch_id, FrameBatchDiscardReason::FatalOutputFailure);
                }
                Ok(())
            },
        )?;
        return Err(io::Error::other(error).into());
    }
    let mut owners = KmsBundleOwners::for_transaction(
        kind,
        Arc::new(
            output_transactions
                .transaction(transaction_id)
                .ok_or_else(|| io::Error::other("queued worker transaction disappeared"))?
                .descriptor()
                .clone(),
        ),
        frozen_cursor_owner_metadata.map(|(revision, _)| revision),
        frozen_cursor_owner_metadata.and_then(|(_, capability_key)| capability_key),
    )
    .map_err(|error| io::Error::other(format!("invalid ready cursor owner: {error:?}")))?;
    owners.set_cursor_trace_reveal(frozen_cursor_trace_reveal);
    let test_policy = if primary_coverage.is_complete() { test_policy } else {
        KmsCommitTestPolicy { primary: KmsTestOnlyPolicy::Required, ..test_policy }
    };
    let job = KmsCommitJob {
        primary_coverage,
        primary_geometry,
        bundle_id:
            crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(token),
        owners,
        output_id: output_transactions.output_id(),
        transaction_id,
        token,
        output_epoch: crate::native_output::OutputEpochId::new(output_generation)
            .expect("KMS output epoch is nonzero"),
        crtc_id,
        kind,
        reservation,
        presentation_timing,
        validation_base,
        queued_at: MonotonicTimestampNs::new(queued_at_ns),
        primary: KmsPrimaryUpdate::Framebuffer {
            framebuffer,
            in_fence: Some(in_fence),
            request_out_fence: true,
        },
        cursor: cursor_update,
        cursor_delivery,
        primary_cursor_presentation,
        cursor_pin: frozen_cursor_owner.and_then(|owner| owner.pin),
        direct_primary_lease: None,
        overlay: if cursor_delivery == crate::native_output::presentation::plane::PresentedCursorDelivery::Software {
            explicit.overlay_detach_for_direct()
        } else {
            explicit.finalize_overlay_plan(server, ready_identity,
                crate::native_output::OutputEpochId::new(output_generation).expect("nonzero output epoch"),
                token, overlay_plan)
        },
        fence_completion_prediction_ns,
        test_only_duration_ns: None,
        pacing_ticket,
        test_policy,
        ready_submit,
    };
    if reservation.overlap_context().is_some() {
        worker.bind_vrr_owner_epoch(server.vrr_owner_epoch(output_transactions.output_id()));
    }
    let queued_descriptor = output_transactions
        .transaction(transaction_id)
        .ok_or_else(|| io::Error::other("queued worker transaction disappeared"))?;
    if let Err(error) = job.validate_against(queued_descriptor.descriptor()) {
        if atomic_commit_arbiter.reject_worker_queued(token).is_none() {
            return Err(io::Error::other(
                "invalid Atomic worker payload could not roll back arbiter reservation",
            )
            .into());
        }
        explicit.fail_worker_submission(token)?;
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(monotonic_now_ns()?),
            |obligations| {
                if let Some(batch_id) = obligations.frame_batch_id() {
                    server
                        .discard_frame_batch(batch_id, FrameBatchDiscardReason::FatalOutputFailure);
                }
                Ok(())
            },
        )?;
        return Err(io::Error::other(format!("invalid Atomic worker payload: {error:?}")).into());
    }
    if let Err(error) = permit.enqueue(job) {
        let failure = error.failure;
        drop(error.job);
        if atomic_commit_arbiter.reject_worker_queued(token).is_none() {
            return Err(io::Error::other(
                "Atomic worker enqueue failed and arbiter rollback did not match",
            )
            .into());
        }
        explicit.fail_worker_submission(token)?;
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(monotonic_now_ns()?),
            |obligations| {
                if let Some(batch_id) = obligations.frame_batch_id() {
                    server
                        .discard_frame_batch(batch_id, FrameBatchDiscardReason::FatalOutputFailure);
                }
                Ok(())
            },
        )?;
        return Err(io::Error::other(format!("Atomic worker enqueue failed: {failure:?}")).into());
    }
    presentation_trace.push(PresentationTransactionEvent::WorkerQueued {
        transaction_id,
        timestamp_ns: queued_at_ns,
    });
    Ok(WorkerQueueOutcome::Queued {
        transaction_id,
        token,
        framebuffer_id: framebuffer,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn queue_atomic_compatibility_frame(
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
    cursor_reveal_trace: Option<
        crate::native_output::presentation::cursor_trace::CursorRevealTraceSnapshot,
    >,
    vrr_policy: VrrPolicy,
) -> NativeResult<WorkerQueueOutcome> {
    let primary_geometry = if oblivion_one::compositor::direct_geometry_enabled() {
        let (width, height) = scanout.dimensions();
        Some(oblivion_one::native::kms::AtomicPlaneGeometry::fullscreen(width, height)
            .map_err(io::Error::other)?)
    } else { None };
    if scanout.compatibility_framebuffer_id().is_none() {
        return Ok(WorkerQueueOutcome::Unavailable(
            KmsWorkerAdmissionError::QueueFull,
        ));
    }
    let permit = match worker.try_reserve_admission_slot() {
        Ok(permit) => permit,
        Err(error) => return Ok(WorkerQueueOutcome::Unavailable(error)),
    };
    let Some(transaction_id) = build_compatibility_transaction(
        output_transactions,
        server,
        scanout,
        output_generation,
        target,
        pacing_mode,
        render_generation,
        cursor,
        cursor_epoch,
        Some(kms_backend),
        vrr_policy,
    )?
    else {
        return Ok(WorkerQueueOutcome::Unavailable(
            KmsWorkerAdmissionError::QueueFull,
        ));
    };
    let queued_at_ns = monotonic_now_ns()?;
    let token = PageFlipToken::new(allocate_native_page_flip_token())
        .expect("allocated native pageflip token is nonzero");
    let framebuffer_id = match scanout.queue_worker_compatibility_submission(token) {
        Ok(framebuffer_id) => framebuffer_id,
        Err(error) => {
            settle_failed_output_transaction(
                output_transactions,
                transaction_id,
                OutputTransactionFailureStage::KmsSubmit,
                MonotonicTimestampNs::new(queued_at_ns),
                |obligations| {
                    if let Some(batch_id) = obligations.frame_batch_id() {
                        server.discard_frame_batch(
                            batch_id,
                            FrameBatchDiscardReason::FatalOutputFailure,
                        );
                    }
                    Ok(())
                },
            )?;
            return Err(error.into());
        }
    };
    let frame_id = match output_transactions
        .transaction(transaction_id)
        .ok_or_else(|| io::Error::other("compatibility worker transaction disappeared"))?
        .descriptor()
        .content()
    {
        OutputTransactionContent::Composited { frame_id, .. } => frame_id,
        _ => {
            return Err(
                io::Error::other("Atomic compatibility transaction is not composited").into(),
            );
        }
    };
    let kind = AtomicCommitKind::CompositedPrimary {
        transaction_id,
        frame_id,
        framebuffer_id,
    };
    if let Err(error) = output_transactions.mark_queued(
        transaction_id,
        output_generation,
        MonotonicTimestampNs::new(queued_at_ns),
    ) {
        scanout.fail_worker_compatibility_submission(token)?;
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::KmsSubmit,
            MonotonicTimestampNs::new(queued_at_ns),
            |_| Ok(()),
        )?;
        return Err(io::Error::other(error).into());
    }
    if let Err(error) = atomic_commit_arbiter.reserve_worker_queued(
        token,
        output_generation,
        crtc_id,
        kind,
        queued_at_ns,
    ) {
        scanout.fail_worker_compatibility_submission(token)?;
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(queued_at_ns),
            |_| Ok(()),
        )?;
        return Err(io::Error::other(error).into());
    }
    let mut owners = KmsBundleOwners::for_transaction(
        kind,
        Arc::new(
            output_transactions
                .transaction(transaction_id)
                .ok_or_else(|| io::Error::other("compatibility worker transaction disappeared"))?
                .descriptor()
                .clone(),
        ),
        cursor_revision,
        cursor_capability_key,
    )
    .map_err(|error| io::Error::other(format!("invalid compatibility cursor owner: {error:?}")))?;
    owners.set_cursor_trace_reveal(cursor_reveal_trace);
    let job = KmsCommitJob {
        primary_coverage: Default::default(),
        primary_geometry,
        bundle_id:
            crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(token),
        owners,
        output_id: output_transactions.output_id(),
        transaction_id,
        token,
        output_epoch: crate::native_output::OutputEpochId::new(output_generation)
            .expect("KMS output epoch is nonzero"),
        crtc_id,
        kind,
        reservation: FramePresentationReservation::Fixed(target),
        presentation_timing: KmsPresentationTiming::Fixed(submit_window),
        validation_base,
        queued_at: MonotonicTimestampNs::new(queued_at_ns),
        primary: KmsPrimaryUpdate::Framebuffer {
            framebuffer: FramebufferId::new(framebuffer_id)
                .ok_or_else(|| io::Error::other("compatibility framebuffer ID is zero"))?,
            in_fence: None,
            request_out_fence: true,
        },
        cursor: cursor.map_or(KmsCursorUpdate::Unchanged, |state| {
            KmsCursorUpdate::Set(state.clone())
        }),
        cursor_delivery,
        primary_cursor_presentation,
        cursor_pin,
        direct_primary_lease: None,
        overlay: Default::default(),
        fence_completion_prediction_ns: None,
        test_only_duration_ns: None,
        pacing_ticket,
        test_policy,
        ready_submit: true,
    };
    let descriptor = output_transactions
        .transaction(transaction_id)
        .ok_or_else(|| io::Error::other("compatibility worker transaction disappeared"))?;
    if let Err(error) = job.validate_against(descriptor.descriptor()) {
        atomic_commit_arbiter.reject_worker_queued(token);
        scanout.fail_worker_compatibility_submission(token)?;
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(queued_at_ns),
            |_| Ok(()),
        )?;
        return Err(
            io::Error::other(format!("invalid compatibility worker payload: {error:?}")).into(),
        );
    }
    if let Err(error) = permit.enqueue(job) {
        let failure = error.failure;
        drop(error.job);
        atomic_commit_arbiter.reject_worker_queued(token);
        scanout.fail_worker_compatibility_submission(token)?;
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(queued_at_ns),
            |obligations| {
                if let Some(batch_id) = obligations.frame_batch_id() {
                    server
                        .discard_frame_batch(batch_id, FrameBatchDiscardReason::FatalOutputFailure);
                }
                Ok(())
            },
        )?;
        return Err(io::Error::other(format!(
            "compatibility worker enqueue failed: {:?}",
            failure
        ))
        .into());
    }
    presentation_trace.push(PresentationTransactionEvent::WorkerQueued {
        transaction_id,
        timestamp_ns: queued_at_ns,
    });
    Ok(WorkerQueueOutcome::Queued {
        transaction_id,
        token,
        framebuffer_id: FramebufferId::new(framebuffer_id)
            .ok_or_else(|| io::Error::other("compatibility framebuffer ID is zero"))?,
    })
}

#[cfg(test)]
pub(super) fn independent_plane_can_precede_ready(
    earlier: PresentationTarget,
    window: KmsSubmitWindow,
    later: PresentationTarget,
    now_ns: u64,
) -> bool {
    use crate::native_output::kms_worker::{ProtectedFixedClaim, fixed_offer_can_admit_before};
    fixed_offer_can_admit_before(earlier, window, now_ns, [ProtectedFixedClaim::target_only(later)])
}

impl NativeRuntime {
    pub(super) fn retain_uncertain_worker_job(
        &mut self,
        job: KmsCommitJob,
    ) -> NativeResult<UncertainJobRetention> {
        if let Err(error) = super::kms_worker_teardown::settle_uncertain_worker_pacing(
            &mut self.head.frame_pacing,
            job.pacing_ticket,
        ) {
            self.head.emergency_quarantined_worker_jobs.push(job);
            return Err(error);
        }
        if matches!(job.kind, AtomicCommitKind::DirectPrimary { .. })
            && let Some(duration_ns) = job.test_only_duration_ns
        {
            self.head.scanout.note_direct_test_only(duration_ns, false);
        }
        let suspended_jobs = &mut self.head.worker_quarantine.jobs;
        let emergency_jobs = &mut self.head.emergency_quarantined_worker_jobs;
        retain_uncertain_job_with_suspension(job, suspended_jobs, emergency_jobs)
    }

    pub(super) fn fail_known_worker_job_impl(&mut self, job: KmsCommitJob) -> NativeResult<()> {
        self.fail_queued_worker_job(
            job,
            AtomicKmsError::new(
                oblivion_one::native::kms::AtomicKmsErrorKind::FlipRejected,
                "KMS worker result notification failed before submit completion",
            ),
            WorkerRejectionKind::TestOnly,
        )
    }

    pub(super) fn stop_kms_worker_admission_for_shutdown(
        &mut self,
    ) -> NativeResult<Option<super::super::kms_worker::WorkerInFlight>> {
        self.abandon_direct_fallback();
        let snapshot = {
            let Some(worker) = self.head.kms_commit_worker.as_ref() else {
                return Ok(None);
            };
            worker.begin_shutdown_quiesce().map_err(|error| {
                io::Error::other(format!("KMS worker shutdown quiesce: {error:?}"))
            })?
        };
        if let Some(job) = snapshot.queued_job {
            self.drop_queued_worker_job_with_reason(
                job,
                OutputTransactionDropReason::SafeAbandonment,
            )?;
        }
        self.head
            .worker_quarantine
            .cursor_sidecars
            .extend(snapshot.pending_sidecar);
        Ok(snapshot.inflight)
    }

    pub(super) fn force_kms_worker_shutdown_abandon(&mut self) -> NativeResult<()> {
        self.abandon_direct_fallback();
        let Some(worker) = self.head.kms_commit_worker.as_ref() else {
            return Ok(());
        };
        let snapshot = worker.force_shutdown_abandon().map_err(|error| {
            io::Error::other(format!("KMS worker forced shutdown abandonment: {error:?}"))
        })?;
        if let Some(job) = snapshot.queued_job {
            self.drop_queued_worker_job_with_reason(
                job,
                OutputTransactionDropReason::SafeAbandonment,
            )?;
        }
        self.head
            .worker_quarantine
            .cursor_sidecars
            .extend(snapshot.pending_sidecar);
        if let Some(inflight) = snapshot.inflight {
            let pacing_cleared =
                super::kms_worker_teardown::record_forced_shutdown_inflight(self, inflight);
            self.perf.log("native.kms_commit_worker", || {
                vec![
                    NativePerfField::str("event", snapshot.disposition.as_str()),
                    NativePerfField::u64("token", inflight.token.get()),
                    NativePerfField::u64("transaction_id", inflight.transaction_id.get()),
                    NativePerfField::bool("pacing_pending_cleared", pacing_cleared),
                ]
            });
        } else {
            self.perf.log("native.kms_commit_worker", || {
                vec![NativePerfField::str("event", snapshot.disposition.as_str())]
            });
        }
        Ok(())
    }

    pub(super) fn settle_forced_shutdown_inflight(
        &mut self,
        identity: super::super::kms_worker::WorkerInFlight,
    ) -> NativeResult<()> {
        let transaction_id = identity.transaction_id;
        let token = identity.token;
        let settled = settle_forced_shutdown_transaction_if_safe(
            self.head.kms_teardown_safety,
            &mut self.head.output_transactions,
            transaction_id,
            token,
            MonotonicTimestampNs::new(monotonic_now_ns()?),
            |obligations| {
                discard_presentation_feedback_obligation(&mut self.server, obligations);
                if let Some(batch_id) = obligations.frame_batch_id() {
                    self.server.complete_frame_batch_after_safe_abandonment(
                        batch_id,
                        FrameBatchDiscardReason::SuspendAbandonment,
                    );
                }
                Ok(())
            },
        )?;
        self.perf.log("native.kms_commit_worker", || {
            let event = if !self.head.kms_teardown_safety.permits_release() {
                "shutdown_transaction_retained_unproven"
            } else if settled {
                "shutdown_transaction_dropped_safe_abandonment"
            } else {
                "shutdown_transaction_already_terminal"
            };
            vec![
                NativePerfField::str("event", event),
                NativePerfField::u64("token", token.get()),
                NativePerfField::u64("transaction_id", transaction_id.get()),
                NativePerfField::str("job_kind", format!("{:?}", identity.kind)),
            ]
        });
        Ok(())
    }

    pub(super) fn check_kms_commit_worker_health(&mut self) -> NativeResult<()> {
        let Some(reason) = self
            .head
            .kms_commit_worker
            .as_ref()
            .and_then(KmsCommitWorkerHandle::fatal_reason)
        else {
            return Ok(());
        };
        let events = self
            .head
            .kms_commit_worker
            .as_ref()
            .map(KmsCommitWorkerHandle::drain_events)
            .unwrap_or_default();
        if let Some(worker) = self.head.kms_commit_worker.as_ref() {
            worker.record_unnotified_fatal_health_check();
        }
        let retained = std::mem::take(&mut self.head.kms_worker_event_batch);
        let mut event_error = None;
        for event in retained.into_iter().chain(events) {
            if let Err(error) = self.process_kms_worker_event(event) {
                event_error = Some(error.to_string());
            }
        }
        let fatal_jobs = self
            .head
            .kms_commit_worker
            .as_ref()
            .map(KmsCommitWorkerHandle::take_fatal_jobs)
            .unwrap_or_default();
        let fatal_sidecar = self
            .head
            .kms_commit_worker
            .as_ref()
            .and_then(KmsCommitWorkerHandle::take_pending_cursor_sidecar);
        let _ = handle_fatal_worker_jobs(fatal_jobs, self, FatalWorkerJobDisposition::Fail)?;
        self.head
            .worker_quarantine
            .cursor_sidecars
            .extend(fatal_sidecar);
        self.quarantine_after_worker_fatal()?;
        if let Some(error) = event_error {
            return Err(io::Error::other(error).into());
        }
        Err(io::Error::other(format!(
            "Atomic KMS worker health check observed fatal state: {reason:?}"
        ))
        .into())
    }

    pub(super) fn quarantine_after_worker_fatal(&mut self) -> NativeResult<()> {
        self.abandon_direct_fallback();
        self.head.frame_scheduler.abandon_for_session_suspend();
        self.head.atomic_commit_arbiter.abandon_for_recovery();
        self.head.deferred_worker_pageflip = None;
        self.head.deferred_worker_completion = None;
        self.head.worker_timeout_pending = None;
        if let Some(token) = self.head.output_render_fence_token.take() {
            self.event_loop.unregister(token)?;
        }
        self.head.scanout.suspend_page_flip()?;
        Ok(())
    }

    pub(super) fn restart_kms_commit_worker_after_recovery(&mut self) -> NativeResult<()> {
        if self.head.kms_commit_worker_transport
            != crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker
        {
            if self.head.modern_color.is_some(){
                return Err(io::Error::other("modern color recovery cannot use synchronous legacy transport").into());
            }
            return Ok(());
        }
        if self.head.kms_commit_worker.is_some() {
            return Err(
                io::Error::other("KMS commit worker still exists during recovery restart").into(),
            );
        }
        if self.head.kms_worker_event_batch.capacity() < 4 {
            self.head.kms_worker_event_batch.reserve(4usize.saturating_sub(self.head.kms_worker_event_batch.len()));
        }
        if let Some(lifecycle)=self.head.modern_color.as_mut(){
            let executor=lifecycle.executor()?;
            let worker=KmsCommitWorkerHandle::start_modern_color(executor)
                .map_err(|e|io::Error::other(format!("modern worker recovery failed: {e:?}")))?;
            let authority=worker.quiesce_authority();
            self.head.kms_commit_worker=Some(worker);
            if let Some(seat)=self.seat_session.as_ref(){seat.install_pre_disable_quiesce_authority(Some(authority));}
            return Ok(());
        }
        let submitter = self
            .head
            .kms_backend
            .atomic()
            .ok_or_else(|| io::Error::other("worker transport has no Atomic backend"))?
            .commit_submitter();
        match KmsCommitWorkerHandle::start_atomic(submitter) {
            Ok(worker) => {
                let quiesce_authority = worker.quiesce_authority();
                self.head.kms_commit_worker = Some(worker);
                if let Some(seat) = self.seat_session.as_ref() {
                    seat.install_pre_disable_quiesce_authority(Some(quiesce_authority));
                }
                Ok(())
            }
            Err(error)
                if self.head.kms_commit_worker_policy
                    == crate::native_output::kms_worker::KmsCommitWorkerPolicy::Auto =>
            {
                eprintln!(
                    "native KMS commit worker: recovery restart failed ({error:?}); using synchronous transport"
                );
                self.head.kms_commit_worker_transport =
                    crate::native_output::kms_worker::KmsCommitWorkerTransport::Synchronous;
                if let Some(seat) = self.seat_session.as_ref() {
                    seat.install_pre_disable_quiesce_authority(None);
                }
                Ok(())
            }
            Err(error) => Err(io::Error::other(format!(
                "native KMS commit worker recovery restart failed: {error:?}"
            ))
            .into()),
        }
    }

    pub(super) fn process_kms_worker_events(&mut self) -> NativeResult<()> {
        let Some(worker) = self.head.kms_commit_worker.as_ref() else {
            return Ok(());
        };
        worker.drain_notified_events_into(&mut self.head.kms_worker_event_batch)?;
        let mut events = std::mem::take(&mut self.head.kms_worker_event_batch);
        let hints = worker.take_overlay_rejection_hints();
        if !hints.is_empty()
            && let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut *self.head.scanout
        {
            for hint in hints { explicit.note_overlay_rejection_hint(hint); }
        }
        let result = process_result_batch(&mut events, |event| self.process_kms_worker_event(event));
        // On failure, keep unvisited resource owners for ordered teardown.
        // On success the empty allocation returns to the producer next drain.
        self.head.kms_worker_event_batch = events;
        result
    }

    /// A conservative content-only overlay fast path. The old primary stays
    /// on screen; every changed surface must be covered by its full opaque
    /// plane, and the whole frozen physical scene must otherwise be unchanged.
    pub(super) fn service_overlay_refresh(&mut self) -> NativeResult<bool> {
        use crate::native_output::presentation::{pipeline::PresentedPrimaryState,transaction::OverlayPlaneAssignment};
        use crate::native_output::kms_worker::KmsServiceClass;
        use oblivion_one::compositor::RenderGenerationCause;
        use oblivion_one::native::kms::AtomicOverlayUpdate;
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| crate::native_output::scanout::overlay_flag_enabled(std::env::var_os("TYPHON_KMS_OVERLAY_REFRESH").as_deref()))
            || !self.shutdown.is_running() || !self.session.permits_output()
            || self.parked_head_count() != 0
            || self.head.kms_commit_worker_transport != crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker
            || self.head.confirmed_kms_presentation.mode != OutputPresentationMode::Vsync
            || self.head.confirmed_kms_presentation.output_generation != self.head.output_epoch.get()
            || self.head.pending_output_configuration.is_some()
            || self.head.atomic_commit_arbiter.atomic_commit_pending()
            || self.queued_redraw_requested || self.server.has_pending_frame_prepare_work()
            || self.server.has_pending_screen_capture() || self.server.has_pending_gpu_screencopy()
            || self.server.has_active_commit_timing_ownership()
            || self.server.has_prepared_frame_batch() || self.server.has_submitted_frame_batch()
            || self.head.wallpaper_next_tick_ns.is_some()
            || self.head.cursor_output_arbitration.pending()
            || self.head.scanout.render_worker_busy() || self.head.scanout.output_render_in_progress()
            || self.head.scanout.ready_frame_queued() || self.head.frame_scheduler.visual_work_queued()
            || self.head.frame_scheduler.protocol_work_queued() || self.head.frame_scheduler.worker_submission_queued()
            || self.head.frame_pacing.active.is_some() || self.head.frame_pacing.worker_reservation_present()
            || self.head.scheduled_presentation_target.is_some() || self.head.render_latch_target.is_some()
            || !matches!(self.server.render_generation_cause(),RenderGenerationCause::SurfaceCommit | RenderGenerationCause::SurfaceDamage)
        { return Ok(false); }
        let Some(worker) = self.head.kms_commit_worker.as_ref() else { return Ok(false); };
        let snapshot = self.head.presented_planes;
        if snapshot.cursor.delivery == crate::native_output::presentation::plane::PresentedCursorDelivery::Software { return Ok(false); }
        let Some(PresentedPrimaryState::Composed { token: primary_token,pageflip,.. }) = snapshot.primary else { return Ok(false); };
        let generation = self.head.output_epoch.get();
        let output_id = self.head.output_id;
        let crtc_id = self.head.target.crtc_id;
        if pageflip.output_id != output_id || pageflip.output_epoch != self.head.output_epoch || pageflip.crtc_id != crtc_id {
            return Ok(false);
        }
        let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut *self.head.scanout else { return Ok(false); };
        if !explicit.has_refreshable_overlay(primary_token) || !worker.independent_admission_idle() { return Ok(false); }
        if !worker.optional_overlay_admission_uncongested(generation, monotonic_now_ns()?) { return Ok(false); }
        let Some(previous) = self.head.scene_history.presented_snapshot() else { return Ok(false); };
        if previous.render_generation != self.head.last_rendered_scene_generation
            || previous.render_generation.checked_add(1) != Some(self.server.scene_render_generation())
        { return Ok(false); }
        let resolved = ResolvedNativeFrameScene::from_server(&self.server);
        if !resolved.effects.is_empty() || !resolved.lifecycle.samples.is_empty()
            || resolved.window_preview.is_some() || resolved.special_workspace_dim.is_active()
            || !resolved.resize_morphs.is_empty()
            || resolved.wallpaper_echo.is_some() || resolved.workspace_presentation_sample.is_some()
            || resolved.special_workspace_presentation.is_some()
        { return Ok(false); }
        let next = NativeFrameSceneSnapshot::from_resolved_frame_scene(output_id,previous.frame_id,&resolved,previous.cursor_damage);
        let Some(changed) = self.head.scene_history.overlay_refresh_changes(&next) else { return Ok(false); };
        let samples: Vec<_> = resolved.surfaces.iter().filter_map(|surface|
            self.server.presentation_commit_key_for_renderable_surface(surface)).collect();
        drop(resolved);
        let Some(overlay) = explicit.prepare_overlay_refresh(&self.head.kms_backend,&self.server,primary_token,
            &previous.scene,&next.scene,&changed) else { return Ok(false); };
        let now = MonotonicTimestampNs::new(monotonic_now_ns()?);
        let budget = worker.optional_dispatch_budget_ns(KmsServiceClass::OverlayDelta,generation);
        let mut planner = self.head.presentation_deadline;
        let Some(target) = planner.plan_normal(now,Duration::from_nanos(budget.saturating_mul(2)
            .saturating_add(self.head.presentation_timing.apply_guard_ns()))) else { return Ok(false); };
        if target.estimated || !target.is_binding() { return Ok(false); }
        let Ok(window) = self.head.presentation_timing.submit_window(target.presentation_time.get(),
            target.submit_not_before().get().max(now.get()),budget) else { return Ok(false); };
        if !worker.optional_fixed_admission_fits(target, window, KmsServiceClass::OverlayDelta, generation, monotonic_now_ns()?) {
            return Ok(false);
        }
        let Ok(permit) = worker.try_reserve_idle_cursor() else { return Ok(false); };
        // Do not leave a stale primary buffer-age history usable after
        // accepting a content-changing overlay-only transaction.
        explicit.queue_presented_damage_history_invalidation()?;
        let transaction_id = self.head.output_transactions.allocate_id().map_err(io::Error::other)?;
        let token = PageFlipToken::new(allocate_native_page_flip_token()).expect("nonzero overlay refresh token");
        let kind = AtomicCommitKind::OverlayDelta { transaction_id };
        let assignments = overlay.kms_updates().map_err(io::Error::other)?.into_iter().map(|update| match update {
            AtomicOverlayUpdate::Attach { plane_id,framebuffer,geometry } => Ok(OverlayPlaneAssignment {
                plane_id:plane_id.get(),framebuffer_id:framebuffer.get(),geometry,
            }),
            _ => Err(io::Error::other("overlay refresh cannot detach a plane")),
        }).collect::<io::Result<Vec<_>>>()?;
        let frame_id = next.frame_id;
        let next_generation = next.render_generation;
        let batch = self.server.take_frame_batch_for_render_with_presentation_samples(frame_id,samples);
        if !self.server.commit_timing_submission_is_safe_for_batch(batch,target.presentation_time,target.clock_generation) {
            self.server.restore_frame_batch_after_render_failure(batch);
            return Ok(false);
        }
        let damage = self.server.capture_surface_damage_presentation_for_surface_ids(changed.iter().copied());
        self.server.set_frame_batch_surface_damage(batch,damage);
        let descriptor = match OutputTransaction::overlay_refresh(output_id,transaction_id,generation,now,target,
            primary_token,snapshot.revision,frame_id,assignments,batch,self.head.confirmed_kms_presentation.content_type) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                self.server.restore_frame_batch_after_render_failure(batch);
                return Err(io::Error::other(error).into());
            }
        };
        let owners = match KmsBundleOwners::for_transaction(kind,Arc::new(descriptor.clone()),None,None) {
            Ok(owners) => owners,
            Err(error) => {
                self.server.restore_frame_batch_after_render_failure(batch);
                return Err(io::Error::other(format!("overlay refresh owner: {error:?}")).into());
            }
        };
        let job = KmsCommitJob {
            primary_coverage: Default::default(),
            primary_geometry: None,
            bundle_id: crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(token),
            owners,output_id,transaction_id,token,output_epoch:self.head.output_epoch,crtc_id,kind,
            reservation:FramePresentationReservation::Fixed(target),presentation_timing:KmsPresentationTiming::Fixed(window),
            validation_base:KmsValidationBase::Presented { snapshot,output_id,output_generation:generation,crtc_id },
            queued_at:now,primary:KmsPrimaryUpdate::Unchanged,cursor:KmsCursorUpdate::Unchanged,
            cursor_delivery:snapshot.cursor.delivery,primary_cursor_presentation:KmsPrimaryCursorPresentation::Preserve,
            cursor_pin:None,direct_primary_lease:None,overlay,fence_completion_prediction_ns: None, test_only_duration_ns: None,pacing_ticket:None,
            test_policy:KmsCommitTestPolicy::from_primary(KmsTestOnlyPolicy::Required),ready_submit:false,
        };
        if let Err(error) = job.validate_against(&descriptor) {
            self.server.restore_frame_batch_after_render_failure(batch);
            return Err(io::Error::other(format!("overlay refresh payload: {error:?}")).into());
        }
        if let Err(error) = self.head.output_transactions.insert(descriptor) {
            self.server.restore_frame_batch_after_render_failure(batch);
            return Err(io::Error::other(error).into());
        }
        let queued = self.head.scene_history.queue_overlay_scene(token.get(),next)
            && self.head.output_transactions.mark_queued(transaction_id,generation,now).is_ok()
            && self.head.atomic_commit_arbiter.reserve_worker_queued(token,generation,crtc_id,kind,now.get()).is_ok();
        if !queued || permit.enqueue_opportunistic(job).is_err() {
            self.head.atomic_commit_arbiter.reject_worker_queued(token);
            self.head.scene_history.discard_overlay_scene(token.get());
            settle_failed_output_transaction(&mut self.head.output_transactions,transaction_id,
                OutputTransactionFailureStage::BackendOwnershipTransfer,now,|obligations| {
                    if let Some(batch) = obligations.frame_batch_id() {
                        self.server.restore_frame_batch_after_render_failure(batch);
                    }
                    Ok(())
                })?;
            self.queued_redraw_requested = true;
            return Ok(false);
        }
        // Any next composed render must repair the stale primary content.
        // Its renderer and physical-scene histories are deliberately distinct.
        self.head.last_rendered_scene_generation = next_generation;
        self.perf.log("native.kms_commit_worker",||vec![
            NativePerfField::str("event","overlay_refresh_queued"),
            NativePerfField::u64("token",token.get()),
            NativePerfField::u64("scene_generation",next_generation),
        ]);
        Ok(true)
    }

    /// Low-priority, independent overlay retirement. A complete, unadmitted
    /// READY primary can remain owned while an earlier physical opportunity
    /// retires equivalent overlays. Neither the primary pixels nor its
    /// client obligations are changed by this maintenance operation.
    pub(super) fn service_idle_overlay_retirement(&mut self) -> NativeResult<bool> {
        use crate::native_output::kms_worker::{KmsOverlayUpdate, KmsServiceClass, ProtectedFixedClaim, fixed_offer_can_admit_before};
        use crate::native_output::presentation::pipeline::PresentedPrimaryState;
        if !self.shutdown.is_running() || !self.session.permits_output()
            || self.head.kms_commit_worker_transport != crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker
            || self.head.confirmed_kms_presentation.mode != OutputPresentationMode::Vsync
            || self.head.confirmed_kms_presentation.output_generation != self.head.output_epoch.get()
            || self.head.pending_output_configuration.is_some()
            || self.head.atomic_commit_arbiter.atomic_commit_pending()
            || self.queued_redraw_requested || self.server.has_unowned_frame_work()
            || self.server.has_pending_frame_prepare_work()
            || self.head.scanout.render_worker_busy()
            || self.head.scanout.output_render_in_progress()
            || self.head.frame_scheduler.visual_work_queued()
            || self.head.frame_scheduler.protocol_work_queued()
            || self.head.frame_scheduler.worker_submission_queued()
            || self.head.render_latch_target.is_some()
        { return Ok(false); }
        let protected_cursor = if self.head.cursor_output_arbitration.pending() {
            // A pending image/visibility change, software cursor, retry or
            // mature freshness debt remains strictly higher priority.
            if !super::cycle::ready_primary_reordering_enabled()
                || self.head.cursor_render_mode != NativeCursorRenderMode::Hardware
                || !self.head.atomic_cursor.as_ref().is_some_and(|cursor|
                    cursor.pending_token().is_none()
                    && cursor.desired_epoch() == self.head.cursor_output_arbitration.desired_epoch()
                    && super::presentation_cycle::cursor_position_only(cursor.current(), cursor.desired()))
            { return Ok(false); }
            let Some((opportunity, freshness)) = self.head.cursor_output_arbitration
                .independent_maintenance_protection() else { return Ok(false); };
            let Some(claim) = ProtectedFixedClaim::with_window(opportunity.target,
                opportunity.submit_window, Some(freshness.min(opportunity.service_deadline_ns)))
                else { return Ok(false); };
            Some(claim)
        } else { None };
        let Some(worker) = self.head.kms_commit_worker.as_ref() else { return Ok(false); };
        let protected_cursor = if let Some(claim) = protected_cursor {
            let Some(opportunity) = self.head.cursor_output_arbitration.service_opportunity() else { return Ok(false); };
            let Some(claim) = claim.with_dispatch_floor(opportunity.submit_window,
                worker.optional_dispatch_budget_ns(KmsServiceClass::CursorPlaneDelta, self.head.output_epoch.get()))
                else { return Ok(false); };
            Some(claim)
        } else { None };
        let ready_target = if self.head.scanout.ready_frame_queued() {
            if !super::cycle::ready_primary_reordering_enabled()
                || self.head.frame_pacing.ready_predictive_attempt_id().is_some()
                || self.head.frame_pacing.ready_worker_submission_reserved()
            { return Ok(false); }
            let Some(swap) = self.head.scanout.explicit_output_swapchain() else { return Ok(false); };
            let Some(claim) = super::cycle::protected_ready_bypass_claim(swap, &self.head.output_transactions,
                &self.head.presentation_deadline, self.head.output_epoch.get(),
                self.head.confirmed_kms_presentation, self.head.scheduled_presentation_target)
                else { return Ok(false); };
            let Some(offer) = super::cycle::ready_bypass_offer(claim, swap, &self.head.ready_bypass_budget, worker)
                else { return Ok(false); };
            Some(offer)
        } else {
            if self.head.scheduled_presentation_target.is_some() { return Ok(false); }
            None
        };
        let snapshot = self.head.presented_planes;
        let Some(PresentedPrimaryState::Composed { token: primary_token, pageflip, .. }) = snapshot.primary else { return Ok(false); };
        let generation = self.head.output_epoch.get();
        let crtc_id = self.head.target.crtc_id;
        let output_id = self.head.output_id;
        if pageflip.output_id != output_id || pageflip.output_epoch != self.head.output_epoch || pageflip.crtc_id != crtc_id {
            return Ok(false);
        }
        let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut *self.head.scanout else { return Ok(false); };
        let Some(planes) = explicit.overlay_retirement_planes(primary_token) else {
            if ready_target.is_none() && protected_cursor.is_none()
                && explicit.overlay_switch_requires_recomposition(primary_token) {
                explicit.queue_presented_damage_history_invalidation()?;
                self.queued_redraw_requested = true;
            }
            return Ok(false);
        };
        if ready_target.is_some() {
            if !worker.hol_bypass_lane_available(false) { return Ok(false); }
        } else if !worker.independent_admission_idle() { return Ok(false); }
        let now = MonotonicTimestampNs::new(monotonic_now_ns()?);
        let budget = worker.optional_dispatch_budget_ns(KmsServiceClass::OverlayDelta, generation);
        let mut planner = self.head.presentation_deadline;
        let Some(target) = planner.plan_normal(now, Duration::from_nanos(budget.saturating_mul(2)
            .saturating_add(self.head.presentation_timing.apply_guard_ns()))) else { return Ok(false); };
        if target.estimated { return Ok(false); }
        let Ok(window) = self.head.presentation_timing.submit_window(
            target.presentation_time.get(), target.submit_not_before().get().max(now.get()), budget,
        ) else { return Ok(false); };
        if !worker.optional_fixed_admission_fits(target, window, KmsServiceClass::OverlayDelta, generation, monotonic_now_ns()?) {
            return Ok(false);
        }
        if !fixed_offer_can_admit_before(target, window, now.get(),
            ready_target.into_iter().map(|offer| offer.claim)
                .chain(protected_cursor.map(|claim| claim.with_release_guard(worker.hol_release_guard_ns()))))
        { return Ok(false); }
        let Ok(permit) = worker.try_reserve_idle_cursor() else { return Ok(false); };
        let transaction_id = self.head.output_transactions.allocate_id().map_err(io::Error::other)?;
        let token = PageFlipToken::new(allocate_native_page_flip_token()).expect("nonzero pageflip token");
        let kind = AtomicCommitKind::OverlayDelta { transaction_id };
        let descriptor = OutputTransaction::overlay_retirement(output_id, transaction_id, generation,
            now, target, primary_token, snapshot.revision, planes.clone(),
            self.head.confirmed_kms_presentation.content_type).map_err(io::Error::other)?;
        let owners = KmsBundleOwners::for_transaction(kind, Arc::new(descriptor.clone()), None, None)
            .map_err(|error| io::Error::other(format!("overlay retirement owner: {error:?}")))?;
        let overlay = KmsOverlayUpdate::from_detach_planes(planes)
            .map_err(|_| io::Error::other("invalid overlay retirement plane set"))?;
        let job = KmsCommitJob {
            primary_coverage: Default::default(),
            primary_geometry: None,
            bundle_id: crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(token),
            owners, output_id, transaction_id, token, output_epoch: self.head.output_epoch, crtc_id, kind,
            reservation: FramePresentationReservation::Fixed(target),
            presentation_timing: KmsPresentationTiming::Fixed(window),
            validation_base: KmsValidationBase::Presented { snapshot, output_id, output_generation: generation, crtc_id },
            queued_at: now, primary: KmsPrimaryUpdate::Unchanged, cursor: KmsCursorUpdate::Unchanged,
            cursor_delivery: snapshot.cursor.delivery, primary_cursor_presentation: KmsPrimaryCursorPresentation::Preserve,
            cursor_pin: None, direct_primary_lease: None, overlay, fence_completion_prediction_ns: None, test_only_duration_ns: None,
            pacing_ticket: None, test_policy: KmsCommitTestPolicy::from_primary(KmsTestOnlyPolicy::Required), ready_submit: false,
        };
        job.validate_against(&descriptor).map_err(|error| io::Error::other(format!("overlay retirement payload: {error:?}")))?;
        self.head.output_transactions.insert(descriptor).map_err(io::Error::other)?;
        let queued = self.head.output_transactions.mark_queued(transaction_id, generation, now)
            .map_err(io::Error::other)
            .and_then(|_| self.head.atomic_commit_arbiter.reserve_worker_queued(token, generation, crtc_id, kind, now.get()).map_err(io::Error::other));
        if queued.is_err() || permit.enqueue_opportunistic(job).is_err() {
            self.head.atomic_commit_arbiter.reject_worker_queued(token);
            settle_failed_output_transaction(&mut self.head.output_transactions, transaction_id,
                OutputTransactionFailureStage::BackendOwnershipTransfer, now, |_| Ok(()))?;
            self.queued_redraw_requested = true;
            return Ok(false);
        }
        if let Some(offer) = ready_target {
            self.head.ready_bypass_budget.consume(offer.key);
            worker.record_hol_ready_admission(false, offer.fence_pending);
        }
        Ok(true)
    }

    fn validate_submitted_ownership(&self, ownership: &KmsSubmittedOwnership) -> NativeResult<()> {
        let job = &ownership.job;
        if job.output_epoch != self.head.output_epoch
            || self.head.atomic_commit_arbiter.worker_queued_token() != Some(job.token)
            || self.head.atomic_commit_arbiter.worker_queued_kind() != Some(job.kind)
            || !self.head.atomic_commit_arbiter.worker_job_queued()
        {
            return Err(
                io::Error::other("worker success did not match queued Atomic ownership").into(),
            );
        }
        let transaction = self
            .head
            .output_transactions
            .transaction(job.transaction_id)
            .ok_or_else(|| io::Error::other("worker success transaction is missing"))?;
        if !matches!(transaction.state(), OutputTransactionState::Queued { .. }) {
            return Err(io::Error::other("worker success transaction is not queued").into());
        }
        job.validate_submitted_against(transaction.descriptor())
            .map_err(|error| {
                io::Error::other(format!("invalid submitted worker payload: {error:?}"))
            })?;
        Ok(())
    }

    pub(super) fn quarantine_submitted_ownership(
        &mut self,
        mut ownership: KmsSubmittedOwnership,
    ) -> NativeResult<()> {
        if matches!(ownership.job.kind, AtomicCommitKind::DirectPrimary { .. }) {
            // The submitted direct lease is the complete physical ownership
            // record. Keep it intact; suspend_page_flip below only removes
            // compositor-side queue metadata.
            retain_complete_submitted_ownership(
                ownership,
                &mut self.head.emergency_quarantined_submitted_ownership,
            );
        } else {
            if matches!(
                ownership.job.kind,
                AtomicCommitKind::CompositedPrimary { .. }
            ) {
                let compatibility_primary = self
                    .head
                    .output_transactions
                    .transaction(ownership.job.transaction_id)
                    .is_some_and(|transaction| {
                        matches!(
                            transaction.descriptor().planes().primary(),
                            PrimaryPlaneAssignment::CompatibilityFramebuffer { .. }
                        )
                    });
                let result = if compatibility_primary {
                    self.head
                        .scanout
                        .suspend_abandon_worker_compatibility(ownership.job.token)
                } else {
                    self.head.scanout.suspend_abandon_worker_submission(
                        ownership.job.token,
                        &mut ownership.out_fence,
                    )
                };
                if let Err(error) = result {
                    eprintln!(
                        "native KMS worker: submitted output suspension failed; retaining emergency ownership: {error}"
                    );
                }
            }
            retain_complete_submitted_ownership(
                ownership,
                &mut self.head.emergency_quarantined_submitted_ownership,
            );
        }
        self.quarantine_after_worker_fatal()
    }

    pub(super) fn process_kms_worker_event(&mut self, event: KmsWorkerEvent) -> NativeResult<()> {
        let KmsWorkerEvent::Submitted { ownership } = event else {
            return self.process_kms_worker_event_inner(event);
        };
        let completion_output_epoch = ownership.job.output_epoch.get();
        let completion_job_id = ownership.job.bundle_id.get();
        let ownership = match retire_stale_submitted_completion(ownership, self.head.output_epoch) {
            Ok(()) => {
                self.perf
                    .log("native.kms_commit_worker.stale_completion", || {
                        vec![
                            NativePerfField::u64(
                                "completion_output_epoch",
                                completion_output_epoch,
                            ),
                            NativePerfField::u64(
                                "current_output_epoch",
                                self.head.output_epoch.get(),
                            ),
                            NativePerfField::u64("job_id", completion_job_id),
                            NativePerfField::str(
                                "disposition",
                                "retired_stale_transport_ownership",
                            ),
                        ]
                    });
                return Ok(());
            }
            Err(ownership) => ownership,
        };
        let pacing = match self.acknowledge_submitted_worker_pacing(&ownership) {
            Ok(pacing) => pacing,
            Err(error) => {
                if let Some(worker) = self.head.kms_commit_worker.as_ref() {
                    worker.record_result_mismatch();
                }
                return self.quarantine_submitted_after_pacing_error(ownership, error);
            }
        };
        let result = self.process_kms_worker_event_inner(KmsWorkerEvent::Submitted { ownership });
        Self::finish_submitted_worker_pacing(&mut self.head.frame_pacing, pacing, result)
    }

    fn qualify_presentation_fallback_modes_after_rejection(
        &mut self,
        job: &KmsCommitJob,
        rejected_key: crate::native_output::presentation::async_validation::CompositedPresentationValidationKey,
    ) -> NativeResult<()> {
        if rejected_key.presentation_mode != OutputPresentationMode::AdaptiveAsync {
            return Ok(());
        }
        let KmsPrimaryUpdate::Framebuffer { framebuffer, .. } = &job.primary else {
            return Ok(());
        };
        let (touch_cursor, cursor) = match &job.cursor {
            KmsCursorUpdate::Unchanged => (false, None),
            KmsCursorUpdate::Disable => (true, None),
            KmsCursorUpdate::Set(state) => (true, Some(state)),
        };
        let submitter = self
            .head
            .kms_backend
            .atomic_commit_submitter()
            .ok_or_else(|| {
                io::Error::other("presentation fallback validation requires Atomic KMS")
            })?;
        let test_token = PageFlipToken::new(allocate_native_page_flip_token())
            .expect("allocated native pageflip token is nonzero");
        for mode in [
            OutputPresentationMode::AdaptiveSync,
            OutputPresentationMode::Async,
        ] {
            let mut key = rejected_key;
            key.presentation_mode = mode;
            let result = if touch_cursor {
                submitter.test_primary_with_presentation(
                    *framebuffer,
                    test_token,
                    cursor,
                    mode,
                    job.content_type(),
                )
            } else {
                submitter.test_primary_without_cursor_with_presentation(
                    *framebuffer,
                    test_token,
                    mode,
                    job.content_type(),
                )
            };
            self.head
                .scanout
                .note_composited_presentation_validation(key, result.is_ok());
        }
        Ok(())
    }

    fn process_kms_worker_event_inner(&mut self, event: KmsWorkerEvent) -> NativeResult<()> {
        match event {
            KmsWorkerEvent::Submitted { ownership } => {
                if let Err(error) = self.validate_submitted_ownership(&ownership) {
                    if let Some(worker) = self.head.kms_commit_worker.as_ref() {
                        worker.record_result_mismatch();
                    }
                    self.quarantine_submitted_ownership(ownership)?;
                    return Err(error);
                }
                self.head.submitted_worker_ownership.push(ownership);
                let ownership = self
                    .head
                    .submitted_worker_ownership
                    .last_mut()
                    .expect("submitted ownership was just retained");
                if let Some(worker) = self.head.kms_commit_worker.as_ref() {
                    worker.record_submit_ack_delay(
                        monotonic_now_ns()?.saturating_sub(ownership.submit_returned_at.get()),
                    );
                }
                if matches!(
                    ownership.job.kind,
                    AtomicCommitKind::CompositedPrimary { .. }
                ) && let Some(key) = ownership
                    .job
                    .owners
                    .primary()
                    .and_then(|owner| owner.transaction.presentation_validation_key())
                {
                    self.head
                        .scanout
                        .note_composited_presentation_validation(key, true);
                }
                let trace_snapshot = ownership.job.owners.trace_reveal();
                let trace_identity = crate::native_output::CursorRevealPhysicalIdentity {
                    output_id: ownership.job.output_id,
                    output_generation: ownership.job.output_epoch.get(),
                    crtc_id: ownership.job.crtc_id,
                    token: ownership.job.token,
                };
                if let Some(snapshot) = trace_snapshot
                    && let Some(ledger) = self.cursor_reveal_trace.as_mut()
                {
                    ledger.bind(trace_identity, snapshot);
                }
                let transaction_id = ownership.job.transaction_id;
                let token = ownership.job.token;
                let kind = ownership.job.kind;
                let queued_at = ownership.job.queued_at.get();
                let submit_started_at = ownership.submit_started_at.get();
                let submit_returned_at = ownership.submit_returned_at.get();
                record_composited_primary_worker_timing(
                    &mut self.head.render_journal,
                    kind,
                    WorkerTimingJournalSample {
                        queue_residency_ns: ownership.queue_residency_ns,
                        ioctl_duration_ns: ownership.ioctl_duration_ns,
                        pre_submit_duration_ns: ownership.pre_submit_duration_ns,
                        dispatch_duration_ns: ownership.dispatch_duration_ns,
                        submit_wake_lateness_ns: ownership.submit_wake_lateness_ns,
                        submission_budget_ns: ownership.submission_budget_ns,
                    },
                );
                let _output_epoch = ownership.job.output_epoch;
                let cursor = ownership.job.cursor.clone();
                let sidecar_owner = ownership
                    .job
                    .owners
                    .cursor()
                    .filter(|owner| owner.sidecar_id.is_some())
                    .cloned();
                let out_fence = ownership.out_fence.take();
                let direct_validation_key = ownership.job.tested_direct_validation_key();
                let direct_primary_lease = ownership.job.direct_primary_lease.take();
                if matches!(kind, AtomicCommitKind::DirectPrimary { .. }) {
                    if ownership.job.test_policy.effective() == KmsTestOnlyPolicy::Required
                        && let Some(duration_ns) = ownership.job.test_only_duration_ns
                    {
                        self.head.scanout.note_direct_test_only(duration_ns, false);
                    }
                    self.head.scanout.note_direct_real_submit_attempt(false);
                    self.head.scanout.note_direct_worker_submission(
                        matches!(
                            ownership.job.test_policy.effective(),
                            KmsTestOnlyPolicy::Required
                        ),
                        submit_started_at,
                        submit_returned_at,
                    );
                }
                let transaction = self
                    .head
                    .output_transactions
                    .transaction(transaction_id)
                    .ok_or_else(|| io::Error::other("worker success transaction is missing"))?
                    .descriptor()
                    .clone();
                let compatibility_primary = matches!(
                    transaction.planes().primary(),
                    PrimaryPlaneAssignment::CompatibilityFramebuffer { .. }
                );
                let has_out_fence = out_fence.is_some();
                let direct_metadata = if matches!(kind, AtomicCommitKind::DirectPrimary { .. }) {
                    match transaction.content() {
                        OutputTransactionContent::Direct { frame_id, .. } => transaction
                            .obligations()
                            .frame_batch_id()
                            .map(|protocol_batch_id| (frame_id, protocol_batch_id)),
                        _ => None,
                    }
                } else {
                    None
                };
                if matches!(kind, AtomicCommitKind::CompositedPrimary { .. }) {
                    if compatibility_primary {
                        drop(out_fence);
                        self.head
                            .scanout
                            .promote_worker_compatibility_submission(token)?;
                    } else {
                        self.head.scanout.promote_worker_submission(
                            token,
                            out_fence,
                            MonotonicTimestampNs::new(submit_started_at),
                            MonotonicTimestampNs::new(submit_returned_at),
                        )?;
                    }
                } else if matches!(kind, AtomicCommitKind::DirectPrimary { .. }) {
                    let reservation = ownership.job.reservation;
                    debug_assert!(!self.head.scanout.direct_scanout_pending());
                    debug_assert!(direct_primary_lease.is_some());
                    let Some(direct_primary_lease) = direct_primary_lease else {
                        let mut ownership = self
                            .head
                            .submitted_worker_ownership
                            .pop()
                            .expect("submitted ownership was just retained");
                        ownership.out_fence = out_fence;
                        retain_complete_submitted_ownership(
                            ownership,
                            &mut self.head.emergency_quarantined_submitted_ownership,
                        );
                        self.quarantine_after_worker_fatal()?;
                        return Err(io::Error::other(
                            "direct worker submission has no primary lease",
                        )
                        .into());
                    };
                    let Some((frame_id, protocol_batch_id)) = direct_metadata else {
                        let mut ownership = self
                            .head
                            .submitted_worker_ownership
                            .pop()
                            .expect("submitted ownership was just retained");
                        ownership.job.direct_primary_lease = Some(direct_primary_lease);
                        ownership.out_fence = out_fence;
                        retain_complete_submitted_ownership(
                            ownership,
                            &mut self.head.emergency_quarantined_submitted_ownership,
                        );
                        self.quarantine_after_worker_fatal()?;
                        return Err(io::Error::other(
                            "direct worker transaction has no direct frame metadata",
                        )
                        .into());
                    };
                    let submitted = SubmittedDirectPrimary {
                        transaction_id,
                        token,
                        lease: direct_primary_lease,
                        submit_started_at: MonotonicTimestampNs::new(submit_started_at),
                        submit_returned_at: MonotonicTimestampNs::new(submit_returned_at),
                        out_fence,
                        frame_id,
                        protocol_batch_id,
                        reservation,
                    };
                    if let Err(error) = self.head.scanout.accept_direct_submitted(submitted) {
                        let SubmittedDirectPrimaryError { error, submitted } = *error;
                        let mut ownership = self
                            .head
                            .submitted_worker_ownership
                            .pop()
                            .expect("submitted ownership was just retained");
                        ownership.job.direct_primary_lease = Some(submitted.lease);
                        ownership.out_fence = submitted.out_fence;
                        retain_complete_submitted_ownership(
                            ownership,
                            &mut self.head.emergency_quarantined_submitted_ownership,
                        );
                        self.quarantine_after_worker_fatal()?;
                        return Err(error.into());
                    }
                    debug_assert!(self.head.scanout.direct_scanout_pending());
                    if let Some(validation_key) = direct_validation_key {
                        self.head
                            .scanout
                            .record_direct_validation_success(validation_key);
                    }
                    self.server
                        .complete_direct_frame_callbacks_after_admission(protocol_batch_id);
                } else if has_out_fence {
                    return Err(io::Error::other(
                        "cursor-only worker submission unexpectedly returned an out-fence",
                    )
                    .into());
                }
                if let Some(sidecar) = sidecar_owner.as_ref() {
                    if matches!(kind, AtomicCommitKind::OverlayDelta { .. }) {
                        self.head.output_transactions.mark_queued(sidecar.transaction.id(),
                            ownership.job.output_epoch.get(), MonotonicTimestampNs::new(queued_at))
                            .map_err(io::Error::other)?;
                    } else {
                    prepare_frozen_cursor_presentation_for_submission(
                        &mut self.server,
                        &mut self.head.output_transactions,
                        transaction_id,
                        sidecar.transaction.id(),
                        ownership.job.output_epoch.get(),
                        MonotonicTimestampNs::new(queued_at),
                    )?;
                    }
                }
                let cursor_epoch = if let Some(sidecar) = sidecar_owner.as_ref() {
                    match sidecar.transaction.planes().cursor() {
                        CursorPlaneAssignment::Atomic { desired_epoch, .. } => Some(*desired_epoch),
                        CursorPlaneAssignment::Unchanged | CursorPlaneAssignment::Disabled => None,
                    }
                } else {
                    match kind {
                        AtomicCommitKind::PlaneDelta { cursor_epoch, .. } => Some(cursor_epoch),
                        AtomicCommitKind::OverlayDelta { .. } => None,
                        AtomicCommitKind::CompositedPrimary { .. }
                        | AtomicCommitKind::DirectPrimary { .. } => {
                            match transaction.planes().cursor() {
                                CursorPlaneAssignment::Atomic { desired_epoch, .. } => {
                                    Some(*desired_epoch)
                                }
                                CursorPlaneAssignment::Unchanged
                                | CursorPlaneAssignment::Disabled => None,
                            }
                        }
                    }
                };
                if let Some(cursor_epoch) = cursor_epoch {
                    let (submitted_state, submitted_revision, submitted_capability_key) =
                        if let Some(sidecar) = sidecar_owner.as_ref() {
                            let submitted_state = match &cursor {
                                KmsCursorUpdate::Set(state) => state.clone(),
                                KmsCursorUpdate::Disable => {
                                    let mut hidden = self
                                        .head
                                        .atomic_cursor
                                        .as_ref()
                                        .ok_or_else(|| {
                                            io::Error::other("sidecar submit has no cursor")
                                        })?
                                        .desired()
                                        .clone();
                                    hidden.visible = false;
                                    hidden.framebuffer_id = None;
                                    hidden
                                }
                                KmsCursorUpdate::Unchanged => {
                                    return Err(io::Error::other(
                                        "sidecar submission has no cursor update",
                                    )
                                    .into());
                                }
                            };
                            (submitted_state, sidecar.revision, sidecar.capability_key)
                        } else if matches!(kind, AtomicCommitKind::PlaneDelta { .. }) {
                            let native_cursor =
                                self.head.atomic_cursor.as_mut().ok_or_else(|| {
                                    io::Error::other("cursor worker submit has no cursor")
                                })?;
                            let queued = native_cursor
                                .take_worker_submission(transaction_id, token, cursor_epoch)
                                .inspect_err(|_error| {
                                    if let Some(worker) = self.head.kms_commit_worker.as_ref() {
                                        worker.record_cursor_worker_epoch_mismatch();
                                    }
                                })?;
                            let submitted_state = match cursor {
                                KmsCursorUpdate::Set(state) => {
                                    let matches_queued = if let Some(proof) = ownership.job.owners.late_motion() {
                                        proof.original_state == queued.visual_state
                                            && proof.original_revision == queued.revision
                                            && proof.latest.state == state
                                            && ownership.job.owners.cursor().is_some_and(|owner| {
                                                owner.revision == proof.latest.revision
                                                    && owner.capability_key == queued.capability_key
                                            })
                                    } else {
                                        state == queued.visual_state
                                    };
                                    if !matches_queued {
                                        if let Some(worker) = self.head.kms_commit_worker.as_ref() {
                                            worker.record_cursor_worker_epoch_mismatch();
                                        }
                                        return Err(io::Error::other(
                                        "worker cursor state does not match queued cursor state",
                                    )
                                    .into());
                                    }
                                    state.clone()
                                }
                                KmsCursorUpdate::Disable => queued.visual_state,
                                KmsCursorUpdate::Unchanged => {
                                    return Err(io::Error::other(
                                        "worker cursor submission has no cursor update",
                                    )
                                    .into());
                                }
                            };
                            let revision = ownership.job.owners.late_motion()
                                .map_or(queued.revision, |proof| proof.latest.revision);
                            (submitted_state, revision, queued.capability_key)
                        } else {
                            let submitted_state = match cursor {
                                KmsCursorUpdate::Set(state) => state.clone(),
                                KmsCursorUpdate::Disable => {
                                    let native_cursor =
                                        self.head.atomic_cursor.as_ref().ok_or_else(|| {
                                            io::Error::other("primary cursor submit has no cursor")
                                        })?;
                                    let mut hidden = native_cursor.desired().clone();
                                    hidden.visible = false;
                                    hidden.framebuffer_id = None;
                                    hidden
                                }
                                KmsCursorUpdate::Unchanged => {
                                    return Err(io::Error::other(
                                        "primary cursor submission has no cursor update",
                                    )
                                    .into());
                                }
                            };
                            let submitted_revision = ownership
                                .job
                                .owners
                                .cursor()
                                .map(|owner| owner.revision)
                                .ok_or_else(|| {
                                    io::Error::other(
                                        "primary cursor submit has no frozen cursor revision",
                                    )
                                })?;
                            (
                                submitted_state,
                                submitted_revision,
                                ownership
                                    .job
                                    .owners
                                    .cursor()
                                    .and_then(|owner| owner.capability_key),
                            )
                        };
                    // Logical token/transaction identity stays unchanged; the
                    // actual cursor revision and epoch settle only after submit.
                    let hardware_visible = submitted_state.visible
                        && submitted_state.framebuffer_id.is_some();
                    let planned_cursor_epoch = cursor_epoch;
                    let cursor_epoch = ownership.job.owners.late_motion()
                        .map_or(cursor_epoch, |proof| proof.latest.desired_epoch);
                    if let Some(native_cursor) = self.head.atomic_cursor.as_mut() {
                        if matches!(kind, AtomicCommitKind::PlaneDelta { .. })
                            && sidecar_owner.is_none()
                        {
                            if ownership.job.owners.late_motion().is_some_and(|proof| proof.early) {
                                native_cursor.reconcile_late_motion_ack(&submitted_state, cursor_epoch, submitted_revision);
                            }
                            native_cursor.begin_submission_at_revision_with_capability_key(
                                token,
                                submitted_state,
                                cursor_epoch,
                                submitted_revision,
                                submitted_capability_key,
                            );
                        } else {
                            native_cursor.begin_primary_submission_at_revision_with_capability_key(
                                token,
                                submitted_state,
                                cursor_epoch,
                                submitted_revision,
                                submitted_capability_key,
                            );
                        }
                    }
                    self.head.last_submitted_cursor_epoch = cursor_epoch;
                    if self.presentation_trace.enabled() {
                        self.presentation_trace.push(
                            PresentationTransactionEvent::CursorEpochSubmitted {
                                transaction_id: sidecar_owner.as_ref().map_or(transaction_id, |owner| owner.transaction.id()),
                                output_id: ownership.job.output_id,
                                planned_epoch: planned_cursor_epoch,
                                submitted_epoch: cursor_epoch,
                                motion_revision: submitted_revision.motion.get(),
                                hardware_visible,
                                carrier_transaction_id: transaction_id,
                                submit_started_ns: submit_started_at,
                                queued_at_ns: queued_at,
                                timestamp_ns: submit_returned_at,
                            },
                        );
                    }
                    if ownership.job.owners.late_motion().is_some_and(|proof| proof.early) {
                        self.perf.log("native.cursor_early_motion", || vec![
                            NativePerfField::u64("submitted_epoch", cursor_epoch),
                            NativePerfField::u64("motion_revision", submitted_revision.motion.get()),
                        ]);
                    }
                    if matches!(kind, AtomicCommitKind::PlaneDelta { .. })
                        && sidecar_owner.is_none()
                    {
                        self.head
                            .cursor_output_arbitration
                            .note_plane_delta_submission();
                        self.head.cursor_output_arbitration.consume_submitted_epoch(
                            cursor_epoch,
                            submit_returned_at,
                            self.head
                                .frame_scheduler
                                .next_refresh_deadline_ns(submit_returned_at),
                        );
                        if let Some(worker) = self.head.kms_commit_worker.as_ref() {
                            worker.record_cursor_worker_submit_confirmed();
                            worker.record_cursor_worker_arbitration_consumed();
                        }
                    } else {
                        self.head.cursor_output_arbitration.consume_submitted_epoch(
                            cursor_epoch,
                            submit_returned_at,
                            self.head
                                .frame_scheduler
                                .next_refresh_deadline_ns(submit_returned_at),
                        );
                    }
                }
                self.head
                    .output_transactions
                    .mark_submitted(
                        transaction_id,
                        token,
                        MonotonicTimestampNs::new(submit_returned_at),
                    )
                    .map_err(io::Error::other)?;
                if let Some(sidecar) = sidecar_owner {
                    let sidecar_transaction_id = sidecar.transaction.id();
                    self.head
                        .output_transactions
                        .mark_submitted(
                            sidecar_transaction_id,
                            token,
                            MonotonicTimestampNs::new(submit_returned_at),
                        )
                        .map_err(io::Error::other)?;
                    debug_assert!(
                        self.head
                            .output_transactions
                            .transaction(transaction_id)
                            .is_some_and(|record| {
                                matches!(record.state(), OutputTransactionState::Submitted { .. })
                            })
                    );
                    debug_assert!(
                        self.head
                            .output_transactions
                            .transaction(sidecar_transaction_id)
                            .is_some_and(|record| {
                                matches!(record.state(), OutputTransactionState::Submitted { .. })
                            })
                    );
                    debug_assert!(
                        self.head
                            .output_transactions
                            .transaction(transaction_id)
                            .is_some_and(|record| {
                                record
                                    .descriptor()
                                    .obligations()
                                    .presentation_feedback_batch_id()
                                    .is_none()
                            })
                    );
                    if let Some(batch_id) = self
                        .head
                        .output_transactions
                        .transaction(sidecar_transaction_id)
                        .and_then(|record| {
                            record
                                .descriptor()
                                .obligations()
                                .presentation_feedback_batch_id()
                        })
                    {
                        debug_assert_eq!(
                            self.head
                                .output_transactions
                                .presentation_feedback_owner(batch_id),
                            Some(sidecar_transaction_id)
                        );
                    }
                } else {
                    debug_assert!(
                        self.head
                            .output_transactions
                            .transaction(transaction_id)
                            .is_some_and(|record| {
                                matches!(record.state(), OutputTransactionState::Submitted { .. })
                            })
                    );
                    if let Some(batch_id) = self
                        .head
                        .output_transactions
                        .transaction(transaction_id)
                        .and_then(|record| {
                            record
                                .descriptor()
                                .obligations()
                                .presentation_feedback_batch_id()
                        })
                    {
                        debug_assert_eq!(
                            self.head
                                .output_transactions
                                .presentation_feedback_owner(batch_id),
                            Some(transaction_id)
                        );
                    }
                }
                self.head
                    .atomic_commit_arbiter
                    .mark_kernel_submitted(token, submit_started_at, submit_returned_at)
                    .map_err(io::Error::other)?;
                if compatibility_primary {
                    self.head
                        .frame_scheduler
                        .confirm_kernel_submission(token.get(), submit_returned_at)
                        .map_err(io::Error::other)?;
                }
                let deferred_pageflip = self.head.atomic_commit_arbiter.deferred_pageflip();
                let deferred_completion =
                    self.head.atomic_commit_arbiter.replay_deferred_pageflip();
                if let Some(pageflip) = deferred_pageflip {
                    let Some(completion) = deferred_completion else {
                        return Err(io::Error::other(
                            "queued pageflip was not replayed after Atomic submit acknowledgment",
                        )
                        .into());
                    };
                    self.head.deferred_worker_pageflip = Some(pageflip);
                    self.head.deferred_worker_completion = Some(completion);
                }
                self.presentation_trace
                    .push(PresentationTransactionEvent::KmsSubmitStarted {
                        transaction_id,
                        timestamp_ns: submit_started_at,
                    });
                self.presentation_trace
                    .push(PresentationTransactionEvent::KmsSubmitReturned {
                        transaction_id,
                        timestamp_ns: submit_returned_at,
                    });
                self.perf.log("native.kms_commit_worker", || {
                    vec![
                        NativePerfField::u64(
                            "queue_wait_ns",
                            submit_started_at.saturating_sub(queued_at),
                        ),
                        NativePerfField::u64(
                            "submit_duration_ns",
                            submit_returned_at.saturating_sub(submit_started_at),
                        ),
                    ]
                });
                if matches!(kind, AtomicCommitKind::CompositedPrimary { .. })
                    && self.head.output_render_fence_token.is_none()
                    && let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut *self.head.scanout
                    && let Some(fd) = super::presentation_ready::pending_timing_wake_fd(explicit)
                {
                    // A fixed-primary timing fence may already be signaled
                    // when the submission acknowledgement reaches us. Avoid
                    // registering an immediately readable fd in that case.
                    let observed = self.session.permits_output()
                        && !self.shutdown.is_shutting_down()
                        && self.head.pending_output_configuration.is_none()
                        && super::cycle::observe_pending_render_fence(
                            explicit,
                            &mut self.head.frame_pacing,
                            &mut self.head.render_journal,
                            &mut self.head.adaptive_buffering,
                            &mut self.head.pending_proven_deadline_miss,
                            self.head.presentation_timing.apply_guard_ns(),
                            self.perf,
                        )?;
                    if observed {
                        super::resource_efficiency::note_inline_render_fence_sample();
                    } else {
                        self.head.output_render_fence_token = Some(
                            self.event_loop
                                .register(fd, NativeEventSource::OutputRenderFence)?,
                        );
                    }
                }
            }
            KmsWorkerEvent::TestRejected { job, error } => {
                let speculative = job.reservation.overlap_context().map(|context|(context,job.output_id));
                if job.primary_coverage.is_complete()
                    && matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. })
                    && let Some(key) = job
                        .owners
                        .primary()
                        .and_then(|owner| owner.transaction.presentation_validation_key())
                {
                    self.head
                        .scanout
                        .note_composited_presentation_validation(key, false);
                    self.qualify_presentation_fallback_modes_after_rejection(&job, key)?;
                    self.queued_redraw_requested = true;
                }
                if matches!(job.kind, AtomicCommitKind::DirectPrimary { .. })
                    && let Some(duration_ns) = job.test_only_duration_ns
                {
                    self.head.scanout.note_direct_test_only(duration_ns, true);
                }
                self.fail_queued_worker_job(job, error, WorkerRejectionKind::TestOnly)?;
                if let Some((context,output)) = speculative {
                    self.head.vrr_cadence.note_overlap_discarded(context,self.server.vrr_owner_generation(output),
                        self.head.output_epoch.get(),monotonic_now_ns()?);
                }
            }
            KmsWorkerEvent::SubmitRejected { job, error } => {
                let speculative = job.reservation.overlap_context().map(|context|(context,job.output_id));
                if job.primary_coverage.is_complete()
                    && matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. })
                    && let Some(key) = job
                        .owners
                        .primary()
                        .and_then(|owner| owner.transaction.presentation_validation_key())
                {
                    self.head
                        .scanout
                        .note_composited_presentation_validation(key, false);
                    self.qualify_presentation_fallback_modes_after_rejection(&job, key)?;
                    self.queued_redraw_requested = true;
                }
                if matches!(job.kind, AtomicCommitKind::DirectPrimary { .. }) {
                    if job.test_policy.effective() == KmsTestOnlyPolicy::Required
                        && let Some(duration_ns) = job.test_only_duration_ns
                    {
                        self.head.scanout.note_direct_test_only(duration_ns, false);
                    }
                    self.head.scanout.note_direct_real_submit_attempt(true);
                }
                self.fail_queued_worker_job(job, error, WorkerRejectionKind::RealSubmit)?;
                if let Some((context,output)) = speculative {
                    self.head.vrr_cadence.note_overlap_discarded(context,self.server.vrr_owner_generation(output),
                        self.head.output_epoch.get(),monotonic_now_ns()?);
                }
            }
            KmsWorkerEvent::BusyExhausted { job, error } => {
                let speculative = job.reservation.overlap_context().map(|context|(context,job.output_id));
                self.queued_redraw_requested = true;
                if matches!(job.kind, AtomicCommitKind::DirectPrimary { .. }) {
                    self.head.scanout.note_direct_real_submit_attempt(true);
                }
                self.fail_queued_worker_job(job, error, WorkerRejectionKind::RealSubmit)?;
                if let Some((context,output)) = speculative {
                    self.head.vrr_cadence.note_overlap_discarded(context,self.server.vrr_owner_generation(output),
                        self.head.output_epoch.get(),monotonic_now_ns()?);
                }
            }
            KmsWorkerEvent::BusyDeferred {
                retry_not_before_ns,
                ..
            } => {
                self.head.cursor_output_arbitration.note_kms_busy_retry();
                self.head
                    .cursor_output_arbitration
                    .set_retry_not_before(retry_not_before_ns);
                if self
                    .head
                    .atomic_commit_arbiter
                    .worker_queued_kind()
                    .is_some_and(|kind| matches!(kind, AtomicCommitKind::DirectPrimary { .. }))
                {
                    self.head.scanout.note_direct_real_submit_attempt(false);
                }
            }
            KmsWorkerEvent::PageflipTimeout {
                bundle: _,
                transaction_id: _,
                token,
                detected_at,
            } => {
                if self.head.atomic_commit_arbiter.kernel_commit_submitted()
                    && self.head.atomic_commit_arbiter.pending_atomic_token() == Some(token)
                {
                    self.head.worker_timeout_pending = Some((token, detected_at));
                }
            }
            KmsWorkerEvent::Quiesced {
                returned_jobs,
                returned_sidecar,
            } => {
                for job in returned_jobs {
                    let reason = if self.shutdown.is_shutting_down() {
                        OutputTransactionDropReason::SafeAbandonment
                    } else {
                        OutputTransactionDropReason::SessionSuspended
                    };
                    self.drop_queued_worker_job_with_reason(job, reason)?;
                }
                if let Some(sidecar) = returned_sidecar {
                    self.process_kms_worker_event(KmsWorkerEvent::CursorSidecarReturned {
                        sidecar,
                        reason: CursorSidecarReturnReason::Quiesced,
                    })?;
                }
            }
            KmsWorkerEvent::CursorSidecarReturned { sidecar, reason } => {
                let transaction_id = sidecar.transaction.id();
                if let Some(transaction) = self.head.output_transactions.transaction(transaction_id)
                    && matches!(
                        transaction.state(),
                        OutputTransactionState::Built
                            | OutputTransactionState::Ready { .. }
                            | OutputTransactionState::Queued { .. }
                    )
                {
                    let transfer_to_primary = match sidecar.coupling {
                        crate::native_output::kms_worker::CursorSidecarCoupling::MustBundleWith(
                            primary_transaction_id,
                        ) if reason == CursorSidecarReturnReason::RequiredPrimaryPassedFreeze => {
                            Some(primary_transaction_id)
                        }
                        crate::native_output::kms_worker::CursorSidecarCoupling::Independent
                        | crate::native_output::kms_worker::CursorSidecarCoupling::MustBundleWith(
                            _,
                        ) => None,
                    };
                    settle_returned_cursor_sidecar(
                        &mut self.server,
                        &mut self.head.output_transactions,
                        transaction_id,
                        transfer_to_primary,
                        reason == CursorSidecarReturnReason::RequiredPrimaryPassedFreeze,
                        MonotonicTimestampNs::new(monotonic_now_ns()?),
                    )?;
                }
                self.perf.log("native.kms_commit_worker", || {
                    vec![
                        NativePerfField::str("event", "cursor_sidecar_returned"),
                        NativePerfField::u64("transaction_id", transaction_id.get()),
                        NativePerfField::str("reason", format!("{reason:?}")),
                    ]
                });
                drop(sidecar);
            }
            KmsWorkerEvent::ValidationBaseInvalidated { job, reason, .. } => {
                if job.owners.deferred_cursor()
                    && self.session.permits_output() && !self.shutdown.is_shutting_down()
                    && self.head.output_epoch.get() == job.output_epoch.get()
                {
                    self.cancel_deferred_cursor_job(job)?;
                    return Ok(());
                }
                let expired_transaction = matches!(reason, ValidationBaseInvalidationReason::SpeculativeExpired | ValidationBaseInvalidationReason::SpeculativeContextChanged).then_some(job.transaction_id);
                let disposition = validation_base_invalidation_disposition(
                    self.session.permits_output(),
                    self.shutdown.is_shutting_down(),
                    self.head.output_epoch.get(),
                    job.output_epoch.get(),
                    reason,
                );
                match disposition {
                    ValidationBaseInvalidationDisposition::Replan => {
                        self.replan_invalidated_worker_job(job)?;
                        if let Some(transaction) = expired_transaction {
                            // Restore the exact physical and logical ownership
                            // before terminalizing it; never requeue expired work.
                            let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut *self.head.scanout else {
                                return Err(io::Error::other("expired overlap has no explicit swapchain").into());
                            };
                            let owner = explicit.swapchain()?.ready_identity()
                                .filter(|owner| owner.transaction_id == transaction)
                                .ok_or_else(|| io::Error::other("expired overlap READY ownership mismatch"))?;
                            let now = MonotonicTimestampNs::new(monotonic_now_ns()?);
                            super::cycle::abandon_overtaken_ready(
                                explicit,owner,self.head.output_epoch,
                                &mut self.head.scene_history,&mut self.head.frame_pacing,
                                &mut self.head.frame_scheduler,&mut self.server,
                                &mut self.head.output_transactions,now,
                                Some(&mut self.head.vrr_cadence),
                            )?;
                            super::cycle::recover_or_arm_suspended_output_ownership(
                                explicit,&mut self.event_loop,&mut self.head.output_render_fence_token,
                            )?;
                            queue_visual_work(&mut self.head.frame_pacing,&mut self.head.frame_scheduler,
                                now.get(),self.server.render_generation(),NativeVisualWorkQueueReason::OwnershipRecovery)?;
                        }
                        self.queued_redraw_requested = true;
                    }
                    ValidationBaseInvalidationDisposition::Quarantine => {
                        self.drop_queued_worker_job_with_reason(
                            job,
                            OutputTransactionDropReason::SessionSuspended,
                        )?;
                    }
                }
                self.perf.log("native.kms_commit_worker", || {
                    vec![
                        NativePerfField::str("event", "validation_base_invalidated"),
                        NativePerfField::str(
                            "disposition",
                            match disposition {
                                ValidationBaseInvalidationDisposition::Replan => "replan",
                                ValidationBaseInvalidationDisposition::Quarantine => "suspend",
                            },
                        ),
                        NativePerfField::str("reason", format!("{reason:?}")),
                    ]
                });
            }
            KmsWorkerEvent::Fatal {
                reason,
                uncertain_submit,
            } => {
                return Err(io::Error::other(format!(
                    "Atomic KMS worker fatal event: {reason:?}, uncertain_submit={uncertain_submit}"
                ))
                .into());
            }
        }
        if self.head.deferred_worker_pageflip.is_none() {
            self.validate_output_pipeline().map_err(|error| {
                io::Error::other(format!(
                    "worker completion pipeline mismatch: generation={} crtc={} error={error}",
                    self.head.output_epoch.get(),
                    self.head.target.crtc_id,
                ))
            })?;
        }
        Ok(())
    }
}

fn process_result_batch<T, E>(
    batch: &mut std::collections::VecDeque<T>,
    mut process: impl FnMut(T) -> Result<(), E>,
) -> Result<(), E> {
    while let Some(event) = batch.pop_front() {
        process(event)?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn result_batch_error_preserves_unvisited_resource_owners_and_fifo() {
    let mut batch = std::collections::VecDeque::from([Box::new(1), Box::new(2), Box::new(3)]);
    let mut processed = Vec::new();
    assert_eq!(process_result_batch(&mut batch, |owner| {
        processed.push(*owner);
        if *owner == 1 { Err("terminal") } else { Ok(()) }
    }), Err("terminal"));
    assert_eq!(processed, [1]);
    assert_eq!(batch.iter().map(|owner| **owner).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(process_result_batch(&mut batch, |owner| {
        processed.push(*owner);
        Ok::<_, &str>(())
    }), Ok(()));
    assert_eq!(processed, [1, 2, 3]);
    assert!(batch.is_empty());
}
