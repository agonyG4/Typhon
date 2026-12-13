use std::sync::Arc;

use oblivion_one::compositor::SurfaceDamagePresentation;

use super::*;
use crate::native_output::kms_worker::{
    AttachablePrimary, CursorSidecar, CursorSidecarCoupling, KmsBundleOwners, KmsCommitJob,
    KmsCommitTestPolicy, KmsCommitWorkerHandle, KmsCursorUpdate, KmsPrimaryCursorPresentation,
    KmsPrimaryUpdate, KmsTestOnlyPolicy, KmsValidationBase, KmsWorkerAdmissionError,
};
use crate::native_output::presentation::{
    cursor_trace::CursorRevealTraceSnapshot,
    kms_timing::KmsPresentationTiming,
    plane::{CursorRevision, PresentedCursorDelivery},
    plane_policy::CursorPlaneAction,
    transaction::FramePresentationReservation,
};
use crate::native_output::runtime::presentation_transactions::{
    restore_presentation_feedback_obligation, settle_failed_output_transaction,
    settle_replaced_cursor_sidecar, settle_superseded_output_transaction,
    take_client_cursor_presentation_feedback_batch,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerQueueOutcome {
    Queued {
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
        framebuffer_id: FramebufferId,
    },
    CursorQueued {
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
    },
    SidecarQueued {
        transaction_id: OutputTransactionId,
    },
    Unavailable(KmsWorkerAdmissionError),
}

fn scheduled_kms_test_policy(cursor: &NativeAtomicCursor) -> KmsTestOnlyPolicy {
    match cursor.scheduled_test_policy() {
        KmsCursorTestPolicy::Required => KmsTestOnlyPolicy::Required,
        KmsCursorTestPolicy::NotApplicable | KmsCursorTestPolicy::SkipProven => {
            KmsTestOnlyPolicy::Skip
        }
    }
}

pub(super) enum PlaneDeltaPreparation {
    Return(WorkerQueueOutcome),
    Submit(Box<PlaneDeltaPreparationSubmit>),
}

pub(super) struct PlaneDeltaPreparationSubmit {
    pub(super) transaction_id: OutputTransactionId,
    pub(super) desired: Option<AtomicCursorVisualState>,
    pub(super) cursor_epoch: u64,
    pub(super) owned_revision: Option<CursorRevision>,
    pub(super) cursor_pin: Option<CursorFramebufferPin>,
    pub(super) target: PresentationTarget,
    pub(super) validation_base: KmsValidationBase,
    pub(super) cursor_delivery: PresentedCursorDelivery,
    pub(super) cursor_reveal_trace: Option<CursorRevealTraceSnapshot>,
}

pub(super) fn plane_delta_reservation_outcome(
    result: Result<(), &'static str>,
) -> Result<(), KmsWorkerAdmissionError> {
    result.map_err(|_| KmsWorkerAdmissionError::QueueFull)
}

#[allow(clippy::too_many_arguments, clippy::collapsible_if)]
pub(super) fn queue_plane_delta(
    worker: &KmsCommitWorkerHandle,
    server: &mut OwnCompositorServer,
    cursor: &mut NativeAtomicCursor,
    desired: Option<AtomicCursorVisualState>,
    atomic_commit_arbiter: &mut AtomicCommitArbiter,
    output_transactions: &mut OutputTransactionLedger,
    presentation_trace: &mut PresentationTransactionTraceRing,
    target: PresentationTarget,
    submit_window: KmsSubmitWindow,
    crtc_id: u32,
    output_generation: u64,
    pacing_mode: NativeOutputPacingMode,
    cursor_epoch: u64,
    validation_base: KmsValidationBase,
    attachable_primary: Option<AttachablePrimary>,
    cursor_action: CursorPlaneAction,
    cursor_delivery: PresentedCursorDelivery,
    presentation_mode: OutputPresentationMode,
    content_type: DrmContentType,
    cursor_surface_damage: Option<SurfaceDamagePresentation>,
    cursor_reveal: Option<(u64, u64)>,
    cursor_reveal_trace: Option<CursorRevealTraceSnapshot>,
    deferred: Option<&mut Option<Arc<crate::native_output::kms_worker::DeferredCursorAdmission>>>,
) -> NativeResult<WorkerQueueOutcome> {
    let preparation = prepare_plane_delta_with_presentation(
        worker,
        Some(server),
        cursor,
        desired,
        output_transactions,
        presentation_trace,
        target,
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
        cursor_reveal_trace,
    )?;
    let (
        transaction_id,
        desired,
        cursor_epoch,
        owned_revision,
        promoted_pin,
        target,
        validation_base,
        cursor_delivery,
        cursor_reveal_trace,
    ) = match preparation {
        PlaneDeltaPreparation::Return(outcome) => return Ok(outcome),
        PlaneDeltaPreparation::Submit(preparation) => {
            let PlaneDeltaPreparationSubmit {
                transaction_id,
                desired,
                cursor_epoch,
                owned_revision,
                cursor_pin,
                target,
                validation_base,
                cursor_delivery,
                cursor_reveal_trace,
            } = *preparation;
            (
                transaction_id,
                desired,
                cursor_epoch,
                owned_revision,
                cursor_pin,
                target,
                validation_base,
                cursor_delivery,
                cursor_reveal_trace,
            )
        }
    };
    let permit = match if deferred.is_some() { worker.try_reserve_idle_cursor() } else { worker.try_reserve_admission_slot() } {
        Ok(permit) => permit,
        Err(error) => {
            settle_superseded_output_transaction(
                output_transactions,
                transaction_id,
                None,
                OutputTransactionSupersedeReason::SameContentSuppressed,
                MonotonicTimestampNs::new(monotonic_now_ns()?),
                |obligations| {
                    restore_presentation_feedback_obligation(server, obligations);
                    Ok(())
                },
            )?;
            return Ok(WorkerQueueOutcome::Unavailable(error));
        }
    };
    // Capture a stable timestamp before taking the presentation-only batch.
    // Every path below can then retire the batch without introducing another
    // fallible clock read after ownership has moved out of the compositor.
    let queued_at_ns = monotonic_now_ns()?;
    let token = PageFlipToken::new(allocate_native_page_flip_token())
        .expect("allocated native pageflip token is nonzero");
    let kind = AtomicCommitKind::PlaneDelta {
        transaction_id,
        cursor_epoch,
        framebuffer_id: desired.as_ref().and_then(|state| state.framebuffer_id),
    };
    if let Err(error) = output_transactions.mark_queued(
        transaction_id,
        output_generation,
        MonotonicTimestampNs::new(queued_at_ns),
    ) {
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::KmsSubmit,
            MonotonicTimestampNs::new(queued_at_ns),
            |obligations| {
                restore_presentation_feedback_obligation(server, obligations);
                Ok(())
            },
        )?;
        return Err(io::Error::other(error).into());
    }
    if let Err(reason) =
        plane_delta_reservation_outcome(atomic_commit_arbiter.reserve_worker_queued(
            token,
            output_generation,
            crtc_id,
            kind,
            queued_at_ns,
        ))
    {
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(queued_at_ns),
            |obligations| {
                restore_presentation_feedback_obligation(server, obligations);
                Ok(())
            },
        )?;
        return Ok(WorkerQueueOutcome::Unavailable(reason));
    }
    let descriptor = match output_transactions.transaction(transaction_id) {
        Some(record) => record.descriptor().clone(),
        None => {
            let arbiter_rejected = atomic_commit_arbiter.reject_worker_queued(token).is_some();
            settle_failed_output_transaction(
                output_transactions,
                transaction_id,
                OutputTransactionFailureStage::BackendOwnershipTransfer,
                MonotonicTimestampNs::new(queued_at_ns),
                |obligations| {
                    restore_presentation_feedback_obligation(server, obligations);
                    Ok(())
                },
            )?;
            if !arbiter_rejected {
                return Err(io::Error::other(
                    "queued cursor transaction disappeared and arbiter rollback did not match",
                )
                .into());
            }
            return Err(io::Error::other("queued cursor transaction disappeared").into());
        }
    };
    let mut owners = match KmsBundleOwners::for_transaction(
        kind,
        Arc::new(descriptor),
        Some(owned_revision.unwrap_or_else(|| cursor.desired_revision())),
        desired
            .as_ref()
            .and_then(|state| cursor.capability_key_for(state)),
    ) {
        Ok(owners) => owners,
        Err(error) => {
            let arbiter_rejected = atomic_commit_arbiter.reject_worker_queued(token).is_some();
            settle_failed_output_transaction(
                output_transactions,
                transaction_id,
                OutputTransactionFailureStage::BackendOwnershipTransfer,
                MonotonicTimestampNs::new(queued_at_ns),
                |obligations| {
                    restore_presentation_feedback_obligation(server, obligations);
                    Ok(())
                },
            )?;
            if !arbiter_rejected {
                return Err(io::Error::other(format!(
                    "invalid cursor owner: {error:?}; arbiter rollback did not match"
                ))
                .into());
            }
            return Err(io::Error::other(format!("invalid cursor owner: {error:?}")).into());
        }
    };
    owners.set_cursor_trace_reveal(cursor_reveal_trace);
    let cursor_pin_result = match promoted_pin {
        Some(pin) => Ok(Some(pin)),
        None => desired
            .as_ref()
            .filter(|state| state.framebuffer_id.is_some())
            .map(|state| cursor.pin_framebuffer_for(state))
            .transpose(),
    };
    let cursor_pin = match cursor_pin_result {
        Ok(cursor_pin) => cursor_pin,
        Err(error) => {
            let arbiter_rejected = atomic_commit_arbiter.reject_worker_queued(token).is_some();
            settle_failed_output_transaction(
                output_transactions,
                transaction_id,
                OutputTransactionFailureStage::BackendOwnershipTransfer,
                MonotonicTimestampNs::new(queued_at_ns),
                |obligations| {
                    restore_presentation_feedback_obligation(server, obligations);
                    Ok(())
                },
            )?;
            if !arbiter_rejected {
                return Err(io::Error::other(format!(
                    "cursor framebuffer pin failed: {error}; arbiter rollback did not match"
                ))
                .into());
            }
            return Err(error.into());
        }
    };
    let job = KmsCommitJob {
        primary_coverage: Default::default(),
        primary_geometry: None,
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
        primary: KmsPrimaryUpdate::Unchanged,
        cursor: desired
            .clone()
            .map_or(KmsCursorUpdate::Disable, KmsCursorUpdate::Set),
        cursor_delivery,
        primary_cursor_presentation: KmsPrimaryCursorPresentation::Preserve,
        cursor_pin,
        direct_primary_lease: None,
        overlay: Default::default(),
        fence_completion_prediction_ns: None,
        test_only_duration_ns: None,
        pacing_ticket: None,
        test_policy: KmsCommitTestPolicy::from_cursor(scheduled_kms_test_policy(cursor)),
        ready_submit: false,
    };
    if let Some((constraint_id, constraint_generation)) = cursor_reveal {
        crate::pointer_debug::cursor_presentation_log_lazy(|| {
            format!(
                "event=cursor_freeze constraint={}/{} output_transaction_id={} pageflip_token={} desired_epoch={} frozen_revision={:?} cursor_kms_update={:?} cursor_state={:?} client_source_key=not_available capability_key={:?} framebuffer_pin={:?}",
                constraint_id,
                constraint_generation,
                transaction_id.get(),
                token.get(),
                cursor_epoch,
                owned_revision,
                job.cursor,
                desired,
                job.owners.cursor().and_then(|owner| owner.capability_key),
                job.cursor_pin
                    .as_ref()
                    .map(|pin| pin.framebuffer_id().get())
            )
        });
    }
    let descriptor = output_transactions
        .transaction(transaction_id)
        .ok_or_else(|| io::Error::other("queued cursor transaction disappeared"))?;
    if let Err(error) = job.validate_against(descriptor.descriptor()) {
        atomic_commit_arbiter.reject_worker_queued(token);
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(queued_at_ns),
            |obligations| {
                restore_presentation_feedback_obligation(server, obligations);
                Ok(())
            },
        )?;
        return Err(io::Error::other(format!("invalid cursor worker payload: {error:?}")).into());
    }
    let queued_visual_state = desired.clone().unwrap_or_else(|| {
        let mut hidden = cursor.desired().clone();
        hidden.visible = false;
        hidden.framebuffer_id = None;
        hidden
    });
    let queue_result = match owned_revision {
        Some(revision) => cursor.queue_owned_worker_submission_with_capability_key(
            transaction_id,
            token,
            cursor_epoch,
            revision,
            queued_visual_state,
            desired
                .as_ref()
                .and_then(|state| cursor.capability_key_for(state)),
        ),
        None => cursor.queue_worker_submission_with_capability_key(
            transaction_id,
            token,
            cursor_epoch,
            queued_visual_state,
            desired
                .as_ref()
                .and_then(|state| cursor.capability_key_for(state)),
        ),
    };
    if let Err(error) = queue_result {
        atomic_commit_arbiter.reject_worker_queued(token);
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::BackendOwnershipTransfer,
            MonotonicTimestampNs::new(queued_at_ns),
            |obligations| {
                restore_presentation_feedback_obligation(server, obligations);
                Ok(())
            },
        )?;
        return Err(error.into());
    }
    if let Some(ticket) = deferred {
        *ticket = Some(Arc::new(crate::native_output::kms_worker::DeferredCursorAdmission::from_reserved(permit, job)));
        return Ok(WorkerQueueOutcome::CursorQueued { transaction_id, token });
    }
    if let Err(error) = permit.enqueue(job) {
        let failure = error.failure;
        drop(error.job);
        cursor.cancel_worker_submission(transaction_id, token, cursor_epoch)?;
        atomic_commit_arbiter.reject_worker_queued(token);
        settle_failed_output_transaction(
            output_transactions,
            transaction_id,
            OutputTransactionFailureStage::KmsSubmit,
            MonotonicTimestampNs::new(queued_at_ns),
            |obligations| {
                restore_presentation_feedback_obligation(server, obligations);
                Ok(())
            },
        )?;
        return Err(io::Error::other(format!(
            "cursor Atomic worker enqueue failed: {:?}",
            failure
        ))
        .into());
    }
    presentation_trace.push(PresentationTransactionEvent::WorkerQueued {
        transaction_id,
        timestamp_ns: queued_at_ns,
    });
    worker.record_cursor_worker_queued();
    Ok(WorkerQueueOutcome::CursorQueued {
        transaction_id,
        token,
    })
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(super) fn prepare_plane_delta(
    worker: &KmsCommitWorkerHandle,
    cursor: &mut NativeAtomicCursor,
    desired: Option<AtomicCursorVisualState>,
    output_transactions: &mut OutputTransactionLedger,
    presentation_trace: &mut PresentationTransactionTraceRing,
    target: PresentationTarget,
    crtc_id: u32,
    output_generation: u64,
    pacing_mode: NativeOutputPacingMode,
    cursor_epoch: u64,
    validation_base: KmsValidationBase,
    attachable_primary: Option<AttachablePrimary>,
    cursor_action: CursorPlaneAction,
    cursor_delivery: PresentedCursorDelivery,
    cursor_surface_damage: Option<SurfaceDamagePresentation>,
    cursor_reveal_trace: Option<CursorRevealTraceSnapshot>,
) -> NativeResult<PlaneDeltaPreparation> {
    prepare_plane_delta_with_presentation(
        worker,
        None,
        cursor,
        desired,
        output_transactions,
        presentation_trace,
        target,
        crtc_id,
        output_generation,
        pacing_mode,
        cursor_epoch,
        validation_base,
        attachable_primary,
        cursor_action,
        cursor_delivery,
        OutputPresentationMode::Vsync,
        DrmContentType::Graphics,
        cursor_surface_damage,
        cursor_reveal_trace,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_plane_delta_with_presentation(
    worker: &KmsCommitWorkerHandle,
    mut server: Option<&mut OwnCompositorServer>,
    cursor: &mut NativeAtomicCursor,
    desired: Option<AtomicCursorVisualState>,
    output_transactions: &mut OutputTransactionLedger,
    presentation_trace: &mut PresentationTransactionTraceRing,
    target: PresentationTarget,
    crtc_id: u32,
    output_generation: u64,
    pacing_mode: NativeOutputPacingMode,
    cursor_epoch: u64,
    validation_base: KmsValidationBase,
    attachable_primary: Option<AttachablePrimary>,
    cursor_action: CursorPlaneAction,
    cursor_delivery: PresentedCursorDelivery,
    presentation_mode: OutputPresentationMode,
    content_type: DrmContentType,
    cursor_surface_damage: Option<SurfaceDamagePresentation>,
    cursor_reveal_trace: Option<CursorRevealTraceSnapshot>,
) -> NativeResult<PlaneDeltaPreparation> {
    if matches!(
        cursor_action,
        CursorPlaneAction::AwaitPrimaryTransition | CursorPlaneAction::EmbedInPrimary
    ) || matches!(cursor_action, CursorPlaneAction::MustBundleWith(required)
        if attachable_primary.is_none_or(|primary| primary.transaction_id != required))
    {
        return Ok(PlaneDeltaPreparation::Return(
            WorkerQueueOutcome::Unavailable(KmsWorkerAdmissionError::QueueFull),
        ));
    }
    if !attachable_primary.is_some_and(|carrier| carrier.bundle_identity.is_overlay_only())
        && let Some(promoted) =
        take_promotable_cursor_sidecar(worker, output_transactions.output_id(), output_generation, crtc_id, target)
    {
        let desired = match &promoted.assignment {
            CursorPlaneAssignment::Atomic { state, .. } => state.clone(),
            CursorPlaneAssignment::Disabled => None,
            CursorPlaneAssignment::Unchanged => {
                return Err(io::Error::other("promoted sidecar has no cursor update").into());
            }
        };
        let cursor_epoch = match promoted.assignment {
            CursorPlaneAssignment::Atomic { desired_epoch, .. } => desired_epoch,
            CursorPlaneAssignment::Disabled => cursor_epoch,
            CursorPlaneAssignment::Unchanged => unreachable!(),
        };
        return Ok(PlaneDeltaPreparation::Submit(Box::new(
            PlaneDeltaPreparationSubmit {
                transaction_id: promoted.transaction.id(),
                desired,
                cursor_epoch,
                owned_revision: Some(promoted.revision),
                cursor_pin: promoted.lease,
                target: promoted.deadline,
                // The attachment base was only valid while this sidecar was
                // offered to a particular primary.  Once it is promoted as
                // an independent submission, the caller has already rebased
                // it against the current exact lane state.
                validation_base,
                cursor_delivery: promoted.cursor_delivery,
                cursor_reveal_trace: promoted.trace_reveal,
            },
        )));
    }

    let transaction_id = output_transactions
        .allocate_id()
        .map_err(io::Error::other)?;
    let client_cursor_presentation_key = server.as_deref().and_then(|server| {
        cursor.client_source_key().and_then(|source_key| {
            server.presentation_commit_key_for_surface_commit(
                source_key.surface_id,
                oblivion_one::compositor::SurfaceCommitSequence(source_key.commit_sequence),
            )
        })
    });
    let transaction_created_at = MonotonicTimestampNs::new(monotonic_now_ns()?);
    let sidecar_offer_timestamp = if attachable_primary.is_some() {
        Some(MonotonicTimestampNs::new(monotonic_now_ns()?))
    } else {
        None
    };
    let transaction = OutputTransaction::cursor_plane_delta(
        output_transactions.output_id(),
        transaction_id,
        output_generation,
        transaction_created_at,
        target,
        pacing_mode,
        cursor_epoch,
        desired.clone(),
        OutputReleasePlan::Pageflip,
    )
    .map_err(io::Error::other)?
    .with_presentation_state(presentation_mode, content_type)
    .map_err(io::Error::other)?
    .with_client_cursor_presentation_key(client_cursor_presentation_key);
    let presentation_feedback_batch_id = server.as_deref_mut().and_then(|server| {
        take_client_cursor_presentation_feedback_batch(
            server,
            client_cursor_presentation_key,
            cursor_delivery,
            desired.as_ref().is_some_and(|state| state.visible),
        )
    });
    let transaction = match presentation_feedback_batch_id {
        Some(batch_id) => transaction
            .with_presentation_feedback_batch(batch_id)
            .map_err(io::Error::other)?,
        None => transaction,
    };
    let transaction = if let Some(surface_damage) = cursor_surface_damage {
        transaction.with_surface_damage(surface_damage)
    } else {
        transaction
    };
    if let Err(error) = output_transactions.insert(transaction) {
        if let Some(server) = server {
            if let Some(batch_id) = presentation_feedback_batch_id {
                server.restore_presentation_feedback_batch_after_failure(batch_id);
            }
        }
        return Err(io::Error::other(error).into());
    }
    if presentation_trace.enabled() {
        presentation_trace.push(PresentationTransactionEvent::TransactionBuilt {
            transaction_id,
            timestamp_ns: transaction_created_at.get(),
        });
        super::presentation_transactions::trace_cursor_epoch_transaction(
            output_transactions,
            presentation_trace,
            transaction_id,
        );
    }
    if let Some(outcome) = try_offer_cursor_sidecar(
        worker,
        server,
        cursor,
        desired.as_ref(),
        output_transactions,
        presentation_trace,
        transaction_id,
        target,
        crtc_id,
        output_generation,
        validation_base,
        attachable_primary,
        cursor_action,
        cursor_delivery,
        cursor_reveal_trace,
        sidecar_offer_timestamp,
    )? {
        return Ok(PlaneDeltaPreparation::Return(outcome));
    }
    Ok(PlaneDeltaPreparation::Submit(Box::new(
        PlaneDeltaPreparationSubmit {
            transaction_id,
            desired,
            cursor_epoch,
            owned_revision: Some(cursor.desired_revision()),
            cursor_pin: None,
            target,
            validation_base,
            cursor_delivery,
            cursor_reveal_trace,
        },
    )))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_offer_cursor_sidecar(
    worker: &KmsCommitWorkerHandle,
    mut server: Option<&mut OwnCompositorServer>,
    cursor: &mut NativeAtomicCursor,
    desired: Option<&AtomicCursorVisualState>,
    output_transactions: &mut OutputTransactionLedger,
    presentation_trace: &mut PresentationTransactionTraceRing,
    transaction_id: OutputTransactionId,
    target: PresentationTarget,
    crtc_id: u32,
    _output_generation: u64,
    _validation_base: KmsValidationBase,
    attachable_primary: Option<AttachablePrimary>,
    cursor_action: CursorPlaneAction,
    cursor_delivery: PresentedCursorDelivery,
    cursor_reveal_trace: Option<CursorRevealTraceSnapshot>,
    sidecar_offer_timestamp: Option<MonotonicTimestampNs>,
) -> NativeResult<Option<WorkerQueueOutcome>> {
    let Some(attachable_primary) = attachable_primary else {
        return Ok(None);
    };
    let descriptor = match output_transactions.transaction(transaction_id) {
        Some(record) => record.descriptor(),
        None => {
            settle_superseded_output_transaction(
                output_transactions,
                transaction_id,
                None,
                OutputTransactionSupersedeReason::SameContentSuppressed,
                sidecar_offer_timestamp.unwrap_or(MonotonicTimestampNs::new(monotonic_now_ns()?)),
                |obligations| {
                    if let Some(server) = server.as_deref_mut() {
                        restore_presentation_feedback_obligation(server, obligations);
                    }
                    Ok(())
                },
            )?;
            return Err(io::Error::other("sidecar transaction disappeared").into());
        }
    };
    let settled_at = sidecar_offer_timestamp.unwrap_or(descriptor.created_at());
    let OutputTransactionContent::PlaneDelta {
        cursor_sidecar_id, ..
    } = descriptor.content()
    else {
        unreachable!("cursor plane-delta constructor returned another content kind");
    };
    let coupling = match cursor_action {
        CursorPlaneAction::MustBundleWith(required)
            if required == attachable_primary.transaction_id =>
        {
            CursorSidecarCoupling::MustBundleWith(required)
        }
        CursorPlaneAction::Independent => CursorSidecarCoupling::Independent,
        CursorPlaneAction::AwaitPrimaryTransition | CursorPlaneAction::None => return Ok(None),
        CursorPlaneAction::MustBundleWith(_) | CursorPlaneAction::EmbedInPrimary => {
            return Ok(None);
        }
    };
    // Once a sidecar is offered to this primary, it becomes part of P's
    // frozen bundle regardless of whether the policy required coupling.  The
    // bundle must therefore be tested against P's own immutable base.  A
    // standalone retry receives a fresh Predecessor(P) base only after this
    // attachment attempt has been returned to runtime.
    let sidecar_validation_base = attachable_primary.validation_base;
    let sidecar = match (|| -> NativeResult<CursorSidecar> {
        Ok(CursorSidecar {
            id: cursor_sidecar_id,
            transaction: Arc::new(descriptor.clone()),
            revision: cursor.desired_revision(),
            assignment: descriptor.planes().cursor().clone(),
            lease: desired
                .filter(|state| state.framebuffer_id.is_some())
                .map(|state| cursor.pin_framebuffer_for(state))
                .transpose()?,
            coupling,
            created_at: descriptor.created_at(),
            deadline: target,
            crtc_id,
            test_policy: scheduled_kms_test_policy(cursor),
            cursor_delivery,
            capability_key: desired.and_then(|state| cursor.capability_key_for(state)),
            trace_reveal: cursor_reveal_trace,
            validation_base: sidecar_validation_base,
        })
    })() {
        Ok(sidecar) => sidecar,
        Err(error) => {
            settle_superseded_output_transaction(
                output_transactions,
                transaction_id,
                None,
                OutputTransactionSupersedeReason::SameContentSuppressed,
                settled_at,
                |obligations| {
                    if let Some(server) = server.as_deref_mut() {
                        restore_presentation_feedback_obligation(server, obligations);
                    }
                    Ok(())
                },
            )?;
            return Err(error);
        }
    };
    let offered = if attachable_primary.bundle_identity.is_overlay_only() {
        worker.offer_cursor_sidecar_for_overlay(sidecar, attachable_primary.bundle_identity)
    } else {
        worker.offer_cursor_sidecar(sidecar)
    };
    match offered {
        Ok(replaced) => {
            if let Some(replaced) = replaced {
                if let Some(server) = server.as_deref_mut() {
                    settle_replaced_cursor_sidecar(
                        server,
                        output_transactions,
                        replaced.transaction.id(),
                        transaction_id,
                        settled_at,
                    )?;
                } else {
                    settle_superseded_output_transaction(
                        output_transactions,
                        replaced.transaction.id(),
                        Some(transaction_id),
                        OutputTransactionSupersedeReason::NewerTransaction,
                        settled_at,
                        |_| Ok(()),
                    )?;
                }
            }
            presentation_trace.push(PresentationTransactionEvent::WorkerQueued {
                transaction_id,
                timestamp_ns: settled_at.get(),
            });
            Ok(Some(WorkerQueueOutcome::SidecarQueued { transaction_id }))
        }
        Err(error) => {
            if let Some(server) = server.as_deref_mut() {
                settle_superseded_output_transaction(
                    output_transactions,
                    transaction_id,
                    None,
                    OutputTransactionSupersedeReason::SameContentSuppressed,
                    settled_at,
                    |obligations| {
                        restore_presentation_feedback_obligation(server, obligations);
                        Ok(())
                    },
                )?;
            } else {
                settle_superseded_output_transaction(
                    output_transactions,
                    transaction_id,
                    None,
                    OutputTransactionSupersedeReason::SameContentSuppressed,
                    settled_at,
                    |_| Ok(()),
                )?;
            }
            Ok(Some(WorkerQueueOutcome::Unavailable(error.reason)))
        }
    }
}

pub(super) fn take_promotable_cursor_sidecar(
    worker: &KmsCommitWorkerHandle,
    output_id: oblivion_one::core::OutputId,
    output_generation: u64,
    crtc_id: u32,
    target: PresentationTarget,
) -> Option<CursorSidecar> {
    worker.take_due_independent_cursor_sidecar(output_id, output_generation, crtc_id, target)
}

pub(super) fn cursor_worker_opportunities(
    worker_mode: bool,
    worker: Option<&KmsCommitWorkerHandle>,
    arbiter: &AtomicCommitArbiter,
    attachable_primary: Option<crate::native_output::kms_worker::AttachablePrimary>,
) -> (bool, bool) {
    (
        super::presentation_worker::worker_cursor_queue_available(
            worker_mode,
            worker,
            arbiter,
            attachable_primary,
        ),
        worker_mode && attachable_primary.is_some(),
    )
}
