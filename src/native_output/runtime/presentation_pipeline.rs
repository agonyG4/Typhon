use super::atomic_commit::PendingAtomicCommit;
use super::*;
use crate::native_output::presentation::plane::PresentedPlaneSnapshot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PipelineSnapshotError {
    MissingTransaction {
        owner: &'static str,
        transaction_id: OutputTransactionId,
    },
    TerminalTransactionOwnsResource {
        owner: &'static str,
        transaction_id: OutputTransactionId,
    },
    TransactionStateMismatch {
        owner: &'static str,
        transaction_id: OutputTransactionId,
        actual: OutputTransactionStateKind,
    },
    IdentityMismatch {
        owner: &'static str,
        field: &'static str,
        transaction_id: OutputTransactionId,
    },
    MissingSwapchainRole {
        owner: &'static str,
        transaction_id: OutputTransactionId,
    },
    MissingPresentedDirectOwnership {
        transaction_id: OutputTransactionId,
    },
    UnexpectedSwapchainRole {
        owner: &'static str,
        transaction_id: OutputTransactionId,
    },
    CommitCrtcMismatch {
        owner: &'static str,
        transaction_id: OutputTransactionId,
        expected: u32,
        actual: u32,
    },
    MissingRenderingTarget,
    SwapchainInvariant(Box<OutputSwapchainInvariantError>),
    PipelineInvariant(PipelineValidationError),
}

impl std::fmt::Display for PipelineSnapshotError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for PipelineSnapshotError {}

fn record_for_active_owner<'a>(
    ledger: &'a OutputTransactionLedger,
    owner: &'static str,
    transaction_id: OutputTransactionId,
) -> Result<&'a OutputTransactionRecord, PipelineSnapshotError> {
    if let Some(record) = ledger.transaction(transaction_id) {
        return Ok(record);
    }
    if ledger
        .transaction_including_terminal(transaction_id)
        .is_some()
    {
        return Err(PipelineSnapshotError::TerminalTransactionOwnsResource {
            owner,
            transaction_id,
        });
    }
    Err(PipelineSnapshotError::MissingTransaction {
        owner,
        transaction_id,
    })
}

fn validate_state(
    record: &OutputTransactionRecord,
    owner: &'static str,
    expected: OutputTransactionStateKind,
) -> Result<(), PipelineSnapshotError> {
    let actual = record.state().kind();
    if actual != expected {
        return Err(PipelineSnapshotError::TransactionStateMismatch {
            owner,
            transaction_id: record.descriptor().id(),
            actual,
        });
    }
    Ok(())
}

fn identity_mismatch(
    owner: &'static str,
    field: &'static str,
    transaction_id: OutputTransactionId,
) -> PipelineSnapshotError {
    PipelineSnapshotError::IdentityMismatch {
        owner,
        field,
        transaction_id,
    }
}

fn commit_snapshot(
    owner: &'static str,
    pending: PendingAtomicCommit,
    expected_state: OutputTransactionStateKind,
    swapchain_role: Option<QueuedOutputFrameIdentitySnapshot>,
    ledger: &OutputTransactionLedger,
) -> Result<QueuedCommitSnapshot, PipelineSnapshotError> {
    let (transaction_id, commit_frame_id, commit_framebuffer_id) = match pending.kind {
        AtomicCommitKind::CompositedPrimary {
            transaction_id,
            frame_id,
            framebuffer_id,
        } => (transaction_id, Some(frame_id), Some(framebuffer_id)),
        AtomicCommitKind::DirectPrimary {
            transaction_id,
            direct_token,
            framebuffer_id,
        } => {
            if direct_token != pending.token {
                return Err(identity_mismatch(owner, "direct_token", transaction_id));
            }
            (transaction_id, None, Some(framebuffer_id))
        }
        AtomicCommitKind::PlaneDelta { transaction_id, .. } | AtomicCommitKind::OverlayDelta { transaction_id } => (transaction_id, None, None),
    };
    let record = record_for_active_owner(ledger, owner, transaction_id)?;
    validate_state(record, owner, expected_state)?;
    let descriptor = record.descriptor();
    if descriptor.output_generation() != pending.generation {
        return Err(identity_mismatch(
            owner,
            "output_generation",
            transaction_id,
        ));
    }
    match record.state() {
        OutputTransactionState::Submitted { token, .. }
            if expected_state == OutputTransactionStateKind::Submitted =>
        {
            if token != pending.token {
                return Err(identity_mismatch(owner, "token", transaction_id));
            }
        }
        OutputTransactionState::Queued { .. }
            if expected_state == OutputTransactionStateKind::Queued => {}
        _ => {
            return Err(PipelineSnapshotError::TransactionStateMismatch {
                owner,
                transaction_id,
                actual: record.state().kind(),
            });
        }
    }

    let kind = match (
        pending.kind,
        descriptor.content(),
        descriptor.planes().primary(),
    ) {
        (
            AtomicCommitKind::CompositedPrimary { .. },
            OutputTransactionContent::Composited {
                frame_id,
                render_generation,
                pool_generation,
                ..
            },
            PrimaryPlaneAssignment::CompositorFramebuffer {
                slot,
                framebuffer_id,
            },
        ) => {
            if Some(frame_id) != commit_frame_id {
                return Err(identity_mismatch(owner, "frame_id", transaction_id));
            }
            if Some(framebuffer_id) != commit_framebuffer_id {
                return Err(identity_mismatch(owner, "framebuffer_id", transaction_id));
            }
            let physical = swapchain_role.ok_or(PipelineSnapshotError::MissingSwapchainRole {
                owner,
                transaction_id,
            })?;
            if physical.token != pending.token {
                return Err(identity_mismatch(owner, "swapchain_token", transaction_id));
            }
            if physical.frame.transaction_id != transaction_id {
                return Err(identity_mismatch(
                    owner,
                    "swapchain_transaction_id",
                    transaction_id,
                ));
            }
            if physical.frame.output_id != descriptor.output_id() {
                return Err(identity_mismatch(
                    owner,
                    "swapchain_output_id",
                    transaction_id,
                ));
            }
            if descriptor.obligations().frame_batch_id() != Some(physical.frame.protocol_batch_id) {
                return Err(identity_mismatch(
                    owner,
                    "swapchain_protocol_batch_id",
                    transaction_id,
                ));
            }
            if physical.frame.frame_id != frame_id {
                return Err(identity_mismatch(
                    owner,
                    "swapchain_frame_id",
                    transaction_id,
                ));
            }
            if physical.frame.render_generation != render_generation {
                return Err(identity_mismatch(
                    owner,
                    "swapchain_render_generation",
                    transaction_id,
                ));
            }
            if physical.frame.pool_generation != pool_generation {
                return Err(identity_mismatch(
                    owner,
                    "swapchain_pool_generation",
                    transaction_id,
                ));
            }
            if physical.frame.slot != slot {
                return Err(identity_mismatch(owner, "swapchain_slot", transaction_id));
            }
            if physical.frame.reservation != descriptor.reservation() {
                return Err(identity_mismatch(
                    owner,
                    "swapchain_reservation",
                    transaction_id,
                ));
            }
            PipelineCommitKind::CompositedPrimary {
                transaction_id,
                frame_id,
                slot,
                framebuffer_id,
            }
        }
        (
            AtomicCommitKind::DirectPrimary { framebuffer_id, .. },
            OutputTransactionContent::Direct { key, .. },
            PrimaryPlaneAssignment::ClientFramebuffer {
                key: plane_key,
                framebuffer_id: plane_framebuffer_id,
            },
        ) => {
            if swapchain_role.is_some() {
                return Err(PipelineSnapshotError::UnexpectedSwapchainRole {
                    owner,
                    transaction_id,
                });
            }
            if key != plane_key || framebuffer_id != plane_framebuffer_id {
                return Err(identity_mismatch(owner, "direct_content", transaction_id));
            }
            PipelineCommitKind::DirectPrimary {
                transaction_id,
                key,
                framebuffer_id,
            }
        }
        (
            AtomicCommitKind::OverlayDelta { .. },
            OutputTransactionContent::OverlayDelta { .. },
            PrimaryPlaneAssignment::Unchanged,
        ) => {
            if swapchain_role.is_some()
                || (descriptor.planes().detached_overlays().is_empty() == descriptor.planes().overlays().is_empty())
                || !matches!(descriptor.planes().cursor(), CursorPlaneAssignment::Unchanged)
            {
                return Err(identity_mismatch(owner, "overlay_retirement", transaction_id));
            }
            PipelineCommitKind::OverlayDelta { transaction_id }
        }
        (
            AtomicCommitKind::PlaneDelta {
                cursor_epoch,
                framebuffer_id,
                ..
            },
            OutputTransactionContent::PlaneDelta { changed, .. },
            PrimaryPlaneAssignment::Unchanged,
        ) => {
            if swapchain_role.is_some() {
                return Err(PipelineSnapshotError::UnexpectedSwapchainRole {
                    owner,
                    transaction_id,
                });
            }
            if changed.validate_cursor_delta().is_err() {
                return Err(identity_mismatch(owner, "cursor_epoch", transaction_id));
            }
            match descriptor.planes().cursor() {
                CursorPlaneAssignment::Atomic {
                    desired_epoch,
                    state,
                } if *desired_epoch == cursor_epoch
                    && state.as_ref().and_then(|state| state.framebuffer_id) == framebuffer_id => {}
                _ => return Err(identity_mismatch(owner, "cursor_plan", transaction_id)),
            }
            PipelineCommitKind::PlaneDelta {
                transaction_id,
                cursor_epoch,
                framebuffer_id,
            }
        }
        _ => return Err(identity_mismatch(owner, "content_kind", transaction_id)),
    };

    Ok(QueuedCommitSnapshot {
        token: pending.token,
        output_generation: pending.generation,
        crtc_id: pending.crtc_id,
        reservation: match descriptor.reservation() {
            reservation @ (crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(_)
            | crate::native_output::presentation::transaction::FramePresentationReservation::Variable(_)) => reservation,
            crate::native_output::presentation::transaction::FramePresentationReservation::DeferredO1(
                _,
            ) | crate::native_output::presentation::transaction::FramePresentationReservation::DeferredVrr(_) => return Err(identity_mismatch(owner, "deferred_o1_unbound", transaction_id)),
        },
        kind,
    })
}

pub(super) fn validate_atomic_commit_roles(
    output_generation: u64,
    crtc_id: u32,
    swapchain: &AtomicOutputSwapchain,
    ledger: &OutputTransactionLedger,
    arbiter: &AtomicCommitArbiter,
) -> Result<(Option<QueuedCommitSnapshot>, Option<QueuedCommitSnapshot>), PipelineSnapshotError> {
    let pending_identity = swapchain.pending_identity();
    let queued_identity = swapchain.worker_queued_identity();
    let kernel_submitted = arbiter
        .kernel_submitted_commit()
        .map(|pending| {
            commit_snapshot(
                "kernel_submitted",
                pending,
                OutputTransactionStateKind::Submitted,
                pending_identity,
                ledger,
            )
        })
        .transpose()?;
    if kernel_submitted.is_none()
        && let Some(physical) = pending_identity
    {
        return Err(PipelineSnapshotError::UnexpectedSwapchainRole {
            owner: "swapchain_pending",
            transaction_id: physical.frame.transaction_id,
        });
    }
    let worker_queued_next = arbiter
        .worker_queued_commit()
        .map(|pending| {
            commit_snapshot(
                "worker_queued_next",
                pending,
                OutputTransactionStateKind::Queued,
                queued_identity,
                ledger,
            )
        })
        .transpose()?;
    if worker_queued_next.is_none()
        && let Some(physical) = queued_identity
    {
        return Err(PipelineSnapshotError::UnexpectedSwapchainRole {
            owner: "swapchain_worker_queued",
            transaction_id: physical.frame.transaction_id,
        });
    }
    for (owner, commit) in [
        ("kernel_submitted", kernel_submitted),
        ("worker_queued_next", worker_queued_next),
    ] {
        if let Some(commit) = commit {
            if commit.output_generation != output_generation {
                return Err(PipelineSnapshotError::PipelineInvariant(
                    PipelineValidationError::OutputGenerationMismatch {
                        transaction_id: commit.kind.transaction_id(),
                        expected: output_generation,
                        actual: commit.output_generation,
                    },
                ));
            }
            if commit.crtc_id != crtc_id {
                return Err(PipelineSnapshotError::CommitCrtcMismatch {
                    owner,
                    transaction_id: commit.kind.transaction_id(),
                    expected: crtc_id,
                    actual: commit.crtc_id,
                });
            }
        }
    }
    if kernel_submitted
        .zip(worker_queued_next)
        .is_some_and(|(kernel, worker)| kernel.token == worker.token)
    {
        return Err(PipelineSnapshotError::PipelineInvariant(
            PipelineValidationError::DuplicateCommitToken,
        ));
    }
    Ok((kernel_submitted, worker_queued_next))
}

fn validate_presented_primary(
    current: PresentedPrimaryState,
    swapchain: &AtomicOutputSwapchain,
    direct_ownership: Option<&DirectPrimaryOwnership>,
    output_generation: u64,
    crtc_id: u32,
) -> Result<(), PipelineSnapshotError> {
    match current {
        PresentedPrimaryState::Composed {
            transaction_id,
            token,
            pageflip,
            slot,
            framebuffer_id,
            pool_generation,
            presentation_serial,
        } => {
            if token != pageflip.token {
                return Err(identity_mismatch(
                    "current_composed",
                    "pageflip_token",
                    transaction_id,
                ));
            }
            if pageflip.bundle_id
                != crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(
                    token,
                )
            {
                return Err(identity_mismatch(
                    "current_composed",
                    "bundle_id",
                    transaction_id,
                ));
            }
            if pageflip.output_epoch.get() != output_generation {
                return Err(identity_mismatch(
                    "current_composed",
                    "output_generation",
                    transaction_id,
                ));
            }
            if pageflip.crtc_id != crtc_id {
                return Err(identity_mismatch(
                    "current_composed",
                    "crtc_id",
                    transaction_id,
                ));
            }
            if slot != swapchain.current() {
                return Err(identity_mismatch(
                    "current_composed",
                    "slot",
                    transaction_id,
                ));
            }
            if pool_generation != swapchain.pool_generation() {
                return Err(identity_mismatch(
                    "current_composed",
                    "pool_generation",
                    transaction_id,
                ));
            }
            if presentation_serial != swapchain.presentation_serial() {
                return Err(identity_mismatch(
                    "current_composed",
                    "presentation_serial",
                    transaction_id,
                ));
            }
            if swapchain.current_framebuffer_id().map(|id| id.get()) != Some(framebuffer_id) {
                return Err(identity_mismatch(
                    "current_composed",
                    "framebuffer_id",
                    transaction_id,
                ));
            }
            Ok(())
        }
        PresentedPrimaryState::Direct {
            transaction_id,
            token,
            pageflip,
            surface_id,
            key,
            framebuffer_id,
        } => {
            if token != pageflip.token {
                return Err(identity_mismatch(
                    "current_direct",
                    "pageflip_token",
                    transaction_id,
                ));
            }
            if pageflip.bundle_id
                != crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(
                    token,
                )
            {
                return Err(identity_mismatch(
                    "current_direct",
                    "bundle_id",
                    transaction_id,
                ));
            }
            if pageflip.output_epoch.get() != output_generation {
                return Err(identity_mismatch(
                    "current_direct",
                    "output_generation",
                    transaction_id,
                ));
            }
            if key.output_generation != output_generation {
                return Err(identity_mismatch(
                    "current_direct",
                    "output_generation",
                    transaction_id,
                ));
            }
            if pageflip.crtc_id != crtc_id {
                return Err(identity_mismatch(
                    "current_direct",
                    "crtc_id",
                    transaction_id,
                ));
            }
            let ownership = direct_ownership
                .ok_or(PipelineSnapshotError::MissingPresentedDirectOwnership { transaction_id })?;
            ownership
                .validate_presented_identity(ExpectedPresentedDirectPrimary {
                    transaction_id,
                    token,
                    surface_id,
                    candidate_key: key,
                    framebuffer_id,
                })
                .map_err(|reason| {
                    identity_mismatch(
                        "current_direct",
                        direct_identity_field(reason),
                        transaction_id,
                    )
                })
        }
    }
}

const fn direct_identity_field(reason: DirectRetirementMismatch) -> &'static str {
    match reason {
        DirectRetirementMismatch::MissingOwnership => "presented_ownership",
        DirectRetirementMismatch::SubmittedOwnership => "submitted_ownership",
        DirectRetirementMismatch::WorkerOwnership => "worker_ownership",
        DirectRetirementMismatch::SuspendedOwnership => "suspended_ownership",
        DirectRetirementMismatch::TransactionId => "transaction_id",
        DirectRetirementMismatch::PageflipToken => "pageflip_token",
        DirectRetirementMismatch::CandidateKey => "candidate_key",
        DirectRetirementMismatch::SurfaceId => "surface_id",
        DirectRetirementMismatch::FramebufferId => "framebuffer_id",
    }
}

pub(super) fn require_explicit_output_swapchain(
    scanout: &NativeScanoutBackend,
) -> io::Result<&AtomicOutputSwapchain> {
    scanout
        .explicit_output_swapchain()
        .ok_or_else(|| io::Error::other("explicit Atomic presentation has no output swapchain"))
}

pub(crate) fn initial_presented(
    atomic_cursor: Option<&NativeAtomicCursor>,
) -> PresentedPlaneSnapshot {
    atomic_cursor.map_or_else(
        || PresentedPlaneSnapshot::legacy(None),
        |cursor| PresentedPlaneSnapshot::initial(cursor.presented_plane_state()),
    )
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(super) fn build_output_pipeline_snapshot(
    output_generation: u64,
    pacing_mode: NativeOutputPacingMode,
    swapchain: &AtomicOutputSwapchain,
    ledger: &OutputTransactionLedger,
    arbiter: &AtomicCommitArbiter,
    legacy_primary: Option<PresentedPrimaryState>,
    rendering_target: Option<PresentationTarget>,
    triple_capability: TripleCapability,
    legacy_cursor: Option<&crate::native_output::output::NativeAtomicCursor>,
) -> Result<OutputPipelineSnapshot, PipelineSnapshotError> {
    let mut presented_planes =
        crate::native_output::presentation::plane::PresentedPlaneSnapshot::legacy(legacy_primary);
    if let Some(cursor) = legacy_cursor {
        presented_planes.cursor = cursor.presented_plane_state();
    }
    build_output_pipeline_snapshot_with_presented(
        output_generation,
        7,
        pacing_mode,
        u8::from(pacing_mode == NativeOutputPacingMode::PredictiveTriple) + 1,
        swapchain,
        ledger,
        arbiter,
        None,
        rendering_target,
        triple_capability,
        presented_planes,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_output_pipeline_snapshot_with_presented(
    output_generation: u64,
    crtc_id: u32,
    pacing_mode: NativeOutputPacingMode,
    future_primary_limit: u8,
    swapchain: &AtomicOutputSwapchain,
    ledger: &OutputTransactionLedger,
    arbiter: &AtomicCommitArbiter,
    direct_ownership: Option<&DirectPrimaryOwnership>,
    rendering_target: Option<PresentationTarget>,
    triple_capability: TripleCapability,
    presented_planes: crate::native_output::presentation::plane::PresentedPlaneSnapshot,
) -> Result<OutputPipelineSnapshot, PipelineSnapshotError> {
    swapchain
        .validate_invariants_diagnostic()
        .map_err(|error| PipelineSnapshotError::SwapchainInvariant(Box::new(error)))?;
    if let Some(current) = presented_planes.primary {
        validate_presented_primary(
            current,
            swapchain,
            direct_ownership,
            output_generation,
            crtc_id,
        )?;
    }
    let (kernel_submitted, worker_queued_next) =
        validate_atomic_commit_roles(output_generation, crtc_id, swapchain, ledger, arbiter)?;
    let prepared = if let Some(ready) = swapchain.ready_identity() {
        let record = record_for_active_owner(ledger, "prepared_ready", ready.transaction_id)?;
        let descriptor = record.descriptor();
        match (descriptor.content(), descriptor.planes().primary()) {
            (
                OutputTransactionContent::Composited {
                    frame_id,
                    render_generation,
                    pool_generation,
                    ..
                },
                PrimaryPlaneAssignment::CompositorFramebuffer { slot, .. },
            ) if frame_id == ready.frame_id
                && pool_generation == ready.pool_generation
                && render_generation == ready.render_generation
                && slot == ready.slot
                && descriptor.output_generation() == output_generation =>
            {
                if ready.reservation != descriptor.reservation() {
                    return Err(identity_mismatch(
                        "prepared_ready",
                        "reservation",
                        ready.transaction_id,
                    ));
                }
                match descriptor.reservation() {
                    FramePresentationReservation::Fixed(target) => {
                        validate_state(
                            record,
                            "prepared_ready",
                            OutputTransactionStateKind::Ready,
                        )?;
                        PreparedCompositedState::Ready {
                            transaction_id: ready.transaction_id,
                            slot: ready.slot,
                            reservation: FramePresentationReservation::Fixed(target),
                            fence_state: PreparedFenceState::SubmitWithInFence,
                        }
                    }
                    reservation @ FramePresentationReservation::Variable(_) => {
                        validate_state(
                            record,
                            "prepared_ready",
                            OutputTransactionStateKind::Ready,
                        )?;
                        PreparedCompositedState::Ready {
                            transaction_id: ready.transaction_id,
                            slot: ready.slot,
                            reservation,
                            fence_state: PreparedFenceState::SubmitWithInFence,
                        }
                    }
                    FramePresentationReservation::DeferredO1(_)
                    | FramePresentationReservation::DeferredVrr(_) => {
                        validate_state(
                            record,
                            "prepared_ready_unbound",
                            OutputTransactionStateKind::ReadyUnbound,
                        )?;
                        PreparedCompositedState::ReadyUnbound {
                            transaction_id: ready.transaction_id,
                            slot: ready.slot,
                            fence_state: PreparedFenceState::SubmitWithInFence,
                        }
                    }
                }
            }
            _ => {
                return Err(identity_mismatch(
                    "prepared_ready",
                    "ready_identity",
                    ready.transaction_id,
                ));
            }
        }
    } else if let Some(slot) = swapchain.rendering_slot() {
        let reservation = swapchain
            .rendering_reservation()
            .or_else(|| rendering_target.map(FramePresentationReservation::Fixed))
            .ok_or(PipelineSnapshotError::MissingRenderingTarget)?;
        PreparedCompositedState::Rendering { slot, reservation }
    } else {
        PreparedCompositedState::None
    };
    let snapshot = OutputPipelineSnapshot {
        output_generation,
        future_primary_limit: future_primary_limit.clamp(1, 2),
        pacing_mode,
        presented_planes,
        kernel_submitted,
        worker_queued_next,
        prepared,
        free_compositor_slots: u8::try_from(
            swapchain.admissible_free_slot_count(future_primary_limit),
        )
        .unwrap_or(u8::MAX),
        physical_free_compositor_slots: u8::try_from(swapchain.free_slot_count())
            .unwrap_or(u8::MAX),
        triple_capability,
    };
    snapshot
        .validate()
        .map_err(PipelineSnapshotError::PipelineInvariant)?;
    Ok(snapshot)
}

impl NativeRuntime {
    pub(super) fn validate_output_pipeline(
        &self,
    ) -> Result<Option<OutputPipelineSnapshot>, PipelineSnapshotError> {
        let Some(swapchain) = self.head.scanout.explicit_output_swapchain() else {
            return Ok(None);
        };
        let capability = if swapchain.is_poisoned() {
            TripleCapability::Unavailable(TripleCapabilityBlocker::SwapchainPoisoned)
        } else {
            self.head.adaptive_buffering.capability()
        };
        // The presentation cycle publishes the capability to the controller.
        // Never reconstruct a more permissive admission policy for wake-ups.
        let future_primary_limit = if capability == TripleCapability::Capable {
            self.head.adaptive_buffering.desired_credit()
        } else {
            1
        };
        let queue_congested = self.head.kms_commit_worker_transport
            == crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker
            && self.head.kms_commit_worker.as_ref()
                .is_some_and(|worker| worker.queue_pressure_active(self.head.output_epoch.get()));
        let future_primary_limit = super::presentation_o1::queue_pressure_credit(
            future_primary_limit, self.head.triple_buffer_policy, queue_congested);
        let snapshot = build_output_pipeline_snapshot_with_presented(
            self.head.output_epoch.get(),
            self.head.target.crtc_id,
            self.head.adaptive_buffering.pacing_mode(),
            future_primary_limit,
            swapchain,
            &self.head.output_transactions,
            &self.head.atomic_commit_arbiter,
            self.head.scanout.explicit_presented_direct_ownership(),
            self.head.scheduled_presentation_target,
            capability,
            self.head.presented_planes,
        )?;
        Ok(Some(snapshot))
    }
}

#[cfg(test)]
#[path = "presentation_pipeline_direct_tests.rs"]
mod direct_tests;

#[cfg(test)]
mod tests {
    use super::super::scene_history::{NativeFrameSceneSnapshot, NativeSceneHistory};
    use super::*;
    use std::num::NonZeroU64;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn transaction_id(value: u64) -> OutputTransactionId {
        OutputTransactionId::new(NonZeroU64::new(value).unwrap())
    }

    fn token(value: u64) -> PageFlipToken {
        PageFlipToken::new(value).unwrap()
    }

    fn slots() -> OutputSlotSet {
        OutputSlotSet::new([
            OutputSlotId::new(0).unwrap(),
            OutputSlotId::new(1).unwrap(),
            OutputSlotId::new(2).unwrap(),
        ])
        .unwrap()
    }

    fn swapchain() -> AtomicOutputSwapchain {
        AtomicOutputSwapchain::from_presented_slots(slots(), OutputSlotId::new(0).unwrap(), 1)
            .unwrap()
    }

    fn sync_fd() -> OwnedFd {
        let mut pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        unsafe { libc::close(pipe[1]) };
        unsafe { OwnedFd::from_raw_fd(pipe[0]) }
    }

    fn ready_swapchain() -> AtomicOutputSwapchain {
        let mut swapchain = swapchain();
        let slot = swapchain.acquire_render_slot().unwrap();
        swapchain
            .finish_render(
                slot,
                5,
                crate::egl_renderer::native_fence::NativeRenderFence::from_submission_fd(sync_fd()),
            )
            .unwrap();
        swapchain
    }

    fn scene_snapshot_for_identity(
        identity: OutputFrameIdentitySnapshot,
    ) -> NativeFrameSceneSnapshot {
        NativeFrameSceneSnapshot {
            output_id: identity.output_id,
            frame_id: identity.frame_id,
            render_generation: identity.render_generation,
            scene: super::super::output::NativeSceneSnapshot::default(),
            cursor_damage: super::super::output::NativeCursorDamageBounds::default(),
            presentation: oblivion_one::compositor::PresentationFrameSnapshot::empty_for_output(
                identity.output_id,
            ),
            lifecycle: oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot::default(),
            canonical_scene_evidence: None,
            window_exit_evidence: Vec::new(),
        }
    }

    fn frame_batch(frame_id: u64) -> oblivion_one::compositor::CompositorFrameBatchId {
        static NEXT_SOCKET: AtomicU64 = AtomicU64::new(1);
        let socket = format!(
            "typhon-pipeline-snapshot-test-{}-{}",
            std::process::id(),
            NEXT_SOCKET.fetch_add(1, Ordering::Relaxed),
        );
        let mut server =
            OwnCompositorServer::bind(socket).expect("pipeline snapshot test Wayland socket");
        server.take_frame_batch_for_render(frame_id)
    }

    fn insert_composited(
        ledger: &mut OutputTransactionLedger,
        identity: OutputFrameIdentitySnapshot,
        slot: OutputSlotId,
        framebuffer_id: u32,
    ) {
        insert_composited_for_generation(ledger, identity, slot, framebuffer_id, 1);
    }

    fn insert_composited_for_generation(
        ledger: &mut OutputTransactionLedger,
        identity: OutputFrameIdentitySnapshot,
        slot: OutputSlotId,
        framebuffer_id: u32,
        output_generation: u64,
    ) {
        insert_composited_for_generation_at(
            ledger,
            identity,
            slot,
            framebuffer_id,
            output_generation,
            MonotonicTimestampNs::new(0),
        );
    }

    fn insert_composited_for_generation_at(
        ledger: &mut OutputTransactionLedger,
        identity: OutputFrameIdentitySnapshot,
        slot: OutputSlotId,
        framebuffer_id: u32,
        output_generation: u64,
        ready_at: MonotonicTimestampNs,
    ) {
        let transaction = OutputTransaction::composited(
            ledger.output_id(),
            identity.transaction_id,
            output_generation,
            MonotonicTimestampNs::new(0),
            identity
                .fixed_target()
                .expect("test ready identity is bound"),
            NativeOutputPacingMode::PredictiveTriple,
            identity.frame_id,
            identity.render_generation,
            identity.pool_generation,
            slot,
            framebuffer_id,
            None,
            frame_batch(identity.frame_id),
        )
        .unwrap();
        ledger.insert(transaction).unwrap();
        ledger
            .mark_ready(identity.transaction_id, ready_at)
            .unwrap();
    }

    fn cursor_target() -> PresentationTarget {
        PresentationTarget {
            sequence: 1,
            presentation_time: MonotonicTimestampNs::new(10),
            submit_not_before: MonotonicTimestampNs::new(8),
            render_start_deadline: MonotonicTimestampNs::new(6),
            refresh_interval: std::time::Duration::from_nanos(10),
            reason: PresentationTargetReason::ForcedValidation,
            clock_generation: 1,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                sequence: 1,
                presentation_time: MonotonicTimestampNs::new(10),
                clock_generation: 1,
            },
            selection_evidence: Default::default(),
        }
    }

    fn insert_cursor(ledger: &mut OutputTransactionLedger) -> OutputTransactionId {
        insert_cursor_with_id(ledger, transaction_id(1))
    }

    fn insert_cursor_with_id(
        ledger: &mut OutputTransactionLedger,
        id: OutputTransactionId,
    ) -> OutputTransactionId {
        ledger
            .insert(
                OutputTransaction::cursor_plane_delta(
                    ledger.output_id(),
                    id,
                    1,
                    MonotonicTimestampNs::new(0),
                    cursor_target(),
                    NativeOutputPacingMode::ReactiveDouble,
                    7,
                    Some(AtomicCursorVisualState {
                        visible: true,
                        x: 0,
                        y: 0,
                        hotspot_x: 0,
                        hotspot_y: 0,
                        width: 64,
                        height: 64,
                        framebuffer_id: Some(90),
                        image_generation: 1,
                    }),
                    OutputReleasePlan::Pageflip,
                )
                .unwrap(),
            )
            .unwrap();
        id
    }

    fn direct_key() -> DirectScanoutCandidateKey {
        DirectScanoutCandidateKey {
            primary_geometry: None,
            output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
            content: OutputContentKey::new(
                9,
                NonZeroU64::new(42).unwrap(),
                ContentEpochId::new(NonZeroU64::new(3).unwrap()),
                1920,
                1080,
                0x3432_5241,
                0,
                0,
                1_000,
                0,
            ),
            output_generation: 1,
            cursor_content_key: None,
            color_epoch: 0,
        }
    }

    fn composed_primary(
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
        pageflip: crate::native_output::presentation::plane::PlanePageflipIdentity,
        slot: OutputSlotId,
        framebuffer_id: u32,
        pool_generation: u64,
        presentation_serial: u64,
    ) -> PresentedPrimaryState {
        PresentedPrimaryState::Composed {
            transaction_id,
            token,
            pageflip,
            slot,
            framebuffer_id,
            pool_generation,
            presentation_serial,
        }
    }

    fn completed_composed_fixture(
        history_capacity: usize,
    ) -> (
        AtomicOutputSwapchain,
        OutputTransactionLedger,
        AtomicCommitArbiter,
        PresentedPrimaryState,
    ) {
        completed_composed_fixture_for_generation(history_capacity, 1)
    }

    fn completed_composed_fixture_for_generation(
        history_capacity: usize,
        output_generation: u64,
    ) -> (
        AtomicOutputSwapchain,
        OutputTransactionLedger,
        AtomicCommitArbiter,
        PresentedPrimaryState,
    ) {
        let mut swapchain = ready_swapchain();
        let ready = swapchain.ready_identity().unwrap();
        let mut ledger = OutputTransactionLedger::with_capacities(8, history_capacity);
        insert_composited_for_generation(&mut ledger, ready, ready.slot, 42, output_generation);
        let pageflip = token(11);
        swapchain.submit_ready(pageflip, None).unwrap();
        ledger
            .mark_submitted(ready.transaction_id, pageflip, MonotonicTimestampNs::new(1))
            .unwrap();
        let mut arbiter = AtomicCommitArbiter::new();
        arbiter
            .reserve(
                pageflip,
                output_generation,
                7,
                AtomicCommitKind::CompositedPrimary {
                    transaction_id: ready.transaction_id,
                    frame_id: ready.frame_id,
                    framebuffer_id: 42,
                },
                1,
            )
            .unwrap();
        swapchain.complete_pageflip(pageflip, 1).unwrap();
        arbiter.complete(pageflip, 1, 7);
        ledger
            .mark_presented(
                ready.transaction_id,
                pageflip,
                output_generation,
                MonotonicTimestampNs::new(2),
                Some(1),
            )
            .unwrap();
        let pageflip_identity =
            crate::native_output::presentation::plane::PlanePageflipIdentity::from_pageflip(
                pageflip,
                output_generation,
                7,
            );
        let current = composed_primary(
            ready.transaction_id,
            pageflip,
            pageflip_identity,
            ready.slot,
            42,
            1,
            1,
        );
        (swapchain, ledger, arbiter, current)
    }

    fn assert_presented_primary_mismatch(
        swapchain: &AtomicOutputSwapchain,
        ledger: &OutputTransactionLedger,
        arbiter: &AtomicCommitArbiter,
        current: PresentedPrimaryState,
        field: &'static str,
    ) {
        assert_eq!(
            build_output_pipeline_snapshot_with_presented(
                1,
                7,
                NativeOutputPacingMode::ReactiveDouble,
                1,
                swapchain,
                ledger,
                arbiter,
                None,
                None,
                TripleCapability::Capable,
                PresentedPlaneSnapshot::legacy(Some(current)),
            ),
            Err(PipelineSnapshotError::IdentityMismatch {
                owner: "current_composed",
                field,
                transaction_id: current.transaction_id(),
            })
        );
    }

    #[test]
    fn recoverable_quarantine_exposes_no_renderable_pipeline_slots() {
        let mut swapchain = swapchain();
        let slot = swapchain.acquire_render_slot().expect("render slot");
        swapchain
            .finish_render(
                slot,
                1,
                crate::egl_renderer::native_fence::NativeRenderFence::from_submission_fd(sync_fd()),
            )
            .expect("ready frame");
        swapchain
            .suspend_abandon_ready()
            .expect("recoverable quarantine");

        let snapshot = build_output_pipeline_snapshot_with_presented(
            1,
            7,
            NativeOutputPacingMode::PredictiveTriple,
            2,
            &swapchain,
            &OutputTransactionLedger::new(),
            &AtomicCommitArbiter::new(),
            None,
            None,
            TripleCapability::Capable,
            PresentedPlaneSnapshot::legacy(None),
        )
        .expect("quarantine remains a valid pipeline state");

        assert_eq!(snapshot.free_compositor_slots, 0);
        assert_eq!(snapshot.physical_free_compositor_slots, 1);
        assert_eq!(snapshot.physical_occupied_compositor_slots(), 2);
    }

    #[test]
    fn swapchain_validation_error_keeps_generation_identity_in_snapshot_error() {
        let mut swapchain = swapchain();
        let mut stale_target = cursor_target();
        stale_target.clock_generation = 2;
        stale_target.physical_claim.clock_generation = 2;
        swapchain
            .acquire_render_slot_for_reservation(
                2,
                FramePresentationReservation::Fixed(stale_target),
            )
            .expect("test creates an old-generation rendering reservation");

        let error = build_output_pipeline_snapshot_with_presented(
            1,
            7,
            NativeOutputPacingMode::ReactiveDouble,
            1,
            &swapchain,
            &OutputTransactionLedger::new(),
            &AtomicCommitArbiter::new(),
            None,
            None,
            TripleCapability::Capable,
            PresentedPlaneSnapshot::legacy(None),
        )
        .expect_err("invalid rendering generation is rejected");

        assert_eq!(
            error,
            PipelineSnapshotError::SwapchainInvariant(Box::new(
                OutputSwapchainInvariantError::RenderingReservationGenerationMismatch {
                    expected_pool_generation: 1,
                    actual_generation: 2,
                },
            )),
            "a generation failure must not be fabricated as slot aliasing"
        );
    }

    #[test]
    fn recovery_primary_none_keeps_current_slot_non_renderable() {
        let mut swapchain = swapchain();
        let current = swapchain.current();
        let snapshot = build_output_pipeline_snapshot_with_presented(
            2,
            7,
            NativeOutputPacingMode::ReactiveDouble,
            1,
            &swapchain,
            &OutputTransactionLedger::new(),
            &AtomicCommitArbiter::new(),
            None,
            None,
            TripleCapability::Capable,
            PresentedPlaneSnapshot::legacy(None),
        )
        .expect("a recovery baseline without primary provenance is valid");

        assert_eq!(snapshot.free_compositor_slots, 2);
        let render_slot = swapchain.acquire_render_slot().expect("a free render slot");
        assert_ne!(render_slot, current);
    }

    #[test]
    fn exact_ready_mapping_builds_snapshot() {
        let swapchain = ready_swapchain();
        let ready = swapchain.ready_identity().unwrap();
        let mut ledger = OutputTransactionLedger::new();
        insert_composited(&mut ledger, ready, ready.slot, 42);

        let snapshot = build_output_pipeline_snapshot(
            1,
            NativeOutputPacingMode::PredictiveTriple,
            &swapchain,
            &ledger,
            &AtomicCommitArbiter::new(),
            None,
            None,
            TripleCapability::Capable,
            None,
        )
        .unwrap();

        assert!(matches!(
            snapshot.prepared,
            PreparedCompositedState::Ready {
                transaction_id,
                slot,
                reservation,
                ..
            } if transaction_id == ready.transaction_id
                && slot == ready.slot
                && reservation == ready.reservation
        ));
    }

    #[test]
    fn validation_base_invalidated_replan_restores_ready_pipeline_and_resubmits_same_frame() {
        let output_generation = 2;
        let crtc_id = 205;
        let mut swapchain = ready_swapchain();
        let ready = swapchain.ready_identity().expect("physical READY frame");
        let ready_at = MonotonicTimestampNs::new(17);
        let mut ledger = OutputTransactionLedger::with_capacities(8, 16);
        insert_composited_for_generation_at(
            &mut ledger,
            ready,
            ready.slot,
            42,
            output_generation,
            ready_at,
        );
        let kind = AtomicCommitKind::CompositedPrimary {
            transaction_id: ready.transaction_id,
            frame_id: ready.frame_id,
            framebuffer_id: 42,
        };
        let mut arbiter = AtomicCommitArbiter::new();
        let mut frame_pacing = NativeFramePacing::from_env();
        frame_pacing.queue_visual(10, ready.render_generation);
        frame_pacing
            .note_render_started(NativeOutputPacingMode::PredictiveTriple, false)
            .expect("pacing render starts");
        frame_pacing
            .bind_physical_output_frame(ready)
            .expect("pacing owner binds to the READY frame");
        frame_pacing.note_ready_frame(11, false);
        let pacing_ticket = frame_pacing
            .reserve_worker_submission(true)
            .expect("READY pacing reservation")
            .expect("worker pacing ticket");

        let mut prior_identity = ready;
        prior_identity.frame_id = ready.frame_id.saturating_sub(1);
        prior_identity.render_generation = ready.render_generation.saturating_sub(1);
        let prior_token = token(2050);
        let mut scene_history =
            NativeSceneHistory::new(scene_snapshot_for_identity(prior_identity));
        assert!(scene_history.replace_ready(scene_snapshot_for_identity(prior_identity)));
        assert!(scene_history.queue_submission(prior_token.get()));
        assert!(scene_history.replace_ready(scene_snapshot_for_identity(ready)));
        let mut frame_scheduler = NativeFrameScheduler::new(60, 0);
        frame_scheduler.note_ready_frame(ready.reservation.fixed_target());
        frame_scheduler.consume_ready_frame();

        let worker_token = token(2051);
        let queued_at = MonotonicTimestampNs::new(30);
        let (submission_fence, _) = swapchain
            .take_ready_for_worker(worker_token, queued_at)
            .expect("physical READY moves to WORKER_QUEUED");
        ledger
            .mark_queued(ready.transaction_id, output_generation, queued_at)
            .expect("logical READY moves to Queued");
        arbiter
            .reserve_worker_queued(
                worker_token,
                output_generation,
                crtc_id,
                kind,
                queued_at.get(),
            )
            .expect("Atomic worker ownership is reserved");
        assert!(scene_history.queue_submission(worker_token.get()));
        assert_eq!(
            scene_history.submitted_frame_id(worker_token.get()),
            Some(ready.frame_id)
        );
        assert!(!frame_scheduler.ready_frame_queued());
        assert_eq!(
            swapchain
                .worker_queued_identity()
                .map(|identity| identity.frame),
            Some(ready)
        );
        assert!(matches!(
            ledger.transaction(ready.transaction_id).unwrap().state(),
            OutputTransactionState::Queued {
                predecessor: OutputTransactionQueuedPredecessor::Ready {
                    ready_at: actual_ready_at,
                },
                ..
            } if actual_ready_at == ready_at
        ));
        assert_eq!(
            crate::native_output::runtime::kms_worker::validation_base_invalidation_disposition(
                true,
                false,
                output_generation,
                output_generation,
                crate::native_output::kms_worker::ValidationBaseInvalidationReason::PresentedRevisionChanged,
            ),
            crate::native_output::runtime::kms_worker::ValidationBaseInvalidationDisposition::Replan
        );

        let output_epoch = oblivion_one::native::OutputEpochId::new(output_generation).unwrap();
        let replan_request = super::super::cycle::ExplicitWorkerReplanRequest {
            output_id: ready.output_id,
            output_epoch,
            crtc_id,
            transaction_id: ready.transaction_id,
            token: worker_token,
            kind,
            frame_id: ready.frame_id,
            framebuffer_id: 42,
            reservation: ready.reservation,
            queued_at,
            ready_submit: true,
            pacing_ticket: Some(pacing_ticket),
            submission_fence_available: true,
        };
        let validated = super::super::cycle::preflight_explicit_worker_replan(
            &swapchain,
            replan_request,
            &scene_history,
            &frame_pacing,
            &frame_scheduler,
            &arbiter,
            &ledger,
        )
        .expect("all worker ownership views agree before mutation");
        let mut submission_fence = Some(submission_fence);
        let mut cursor_owner = None;
        super::super::cycle::restore_explicit_worker_replan(
            validated,
            &mut swapchain,
            &mut submission_fence,
            &mut cursor_owner,
            &mut scene_history,
            &mut frame_pacing,
            &mut frame_scheduler,
            &mut arbiter,
            &mut ledger,
            queued_at.get(),
        )
        .expect("production worker rollback restores all READY ownership");

        assert_eq!(
            ledger.transaction(ready.transaction_id).unwrap().state(),
            OutputTransactionState::Ready { ready_at }
        );
        assert_eq!(swapchain.ready_identity(), Some(ready));
        assert_eq!(swapchain.worker_queued_identity(), None);
        assert_eq!(arbiter.worker_queued_token(), None);
        assert!(!frame_pacing.ready_worker_submission_reserved());
        assert_eq!(
            scene_history.ready_frame_identity(),
            Some((ready.frame_id, ready.render_generation)),
            "replanning must restore the exact submitted scene to READY"
        );
        assert_eq!(scene_history.submitted_frame_id(worker_token.get()), None);
        assert_eq!(
            scene_history.submitted_frame_id(prior_token.get()),
            Some(prior_identity.frame_id),
            "replanning the worker owner preserves the older kernel-submitted scene"
        );
        assert_eq!(
            scene_history.latest_submitted_frame_id(),
            Some(ready.frame_id),
            "latest submitted frame remains historical diagnostic state"
        );
        assert_eq!(
            frame_pacing.ready,
            Some(pacing_ticket.frame_id()),
            "replanning must preserve the READY-origin pacing owner"
        );
        assert_eq!(
            frame_pacing.unsubmitted_physical_identity(),
            Some(ready),
            "replanning must preserve physical pacing identity"
        );
        assert_eq!(ledger.counters().ready, 1);
        assert_eq!(ledger.counters().queued, 0);
        assert!(frame_scheduler.ready_frame_queued());
        assert_eq!(output_epoch.get(), output_generation);
        super::super::cycle::validate_reconfiguration_frame_ownership_for_swapchain(
            &swapchain,
            output_epoch,
            &scene_history,
            &frame_pacing,
            &frame_scheduler,
            &ledger,
        )
        .expect("R1 READY ownership invariant accepts the restored frame");

        let snapshot = build_output_pipeline_snapshot_with_presented(
            output_generation,
            crtc_id,
            NativeOutputPacingMode::PredictiveTriple,
            2,
            &swapchain,
            &ledger,
            &arbiter,
            None,
            None,
            TripleCapability::Capable,
            PresentedPlaneSnapshot::legacy(None),
        )
        .expect("strict pipeline validation accepts the restored prepared READY frame");
        assert!(matches!(
            snapshot.prepared,
            PreparedCompositedState::Ready {
                transaction_id,
                slot,
                ..
            } if transaction_id == ready.transaction_id && slot == ready.slot
        ));

        let retry_token = token(2052);
        let retry_queued_at = MonotonicTimestampNs::new(35);
        let retry_pacing_ticket = frame_pacing
            .reserve_worker_submission(true)
            .expect("READY-origin pacing can reserve the same physical frame again")
            .expect("replacement READY-origin pacing ticket");
        let (retry_fence, _) = swapchain
            .take_ready_for_worker(retry_token, retry_queued_at)
            .expect("the same READY frame can be queued again");
        drop(retry_fence);
        scene_history
            .queue_submission_or_error(retry_token.get())
            .expect("same scene snapshot can be queued under token B");
        frame_scheduler.consume_ready_frame();
        ledger
            .mark_queued(ready.transaction_id, output_generation, retry_queued_at)
            .expect("same transaction can be requeued");
        arbiter
            .reserve_worker_queued(
                retry_token,
                output_generation,
                crtc_id,
                kind,
                retry_queued_at.get(),
            )
            .expect("retry obtains worker Atomic ownership");
        let submitted_at = MonotonicTimestampNs::new(40);
        let submit_returned_at = MonotonicTimestampNs::new(41);
        swapchain
            .promote_worker_queued(retry_token, None, submitted_at, submit_returned_at)
            .expect("same physical frame enters the submitted lane");
        ledger
            .mark_submitted(ready.transaction_id, retry_token, submitted_at)
            .expect("same transaction reaches Submitted");
        arbiter
            .mark_kernel_submitted(retry_token, submitted_at.get(), submit_returned_at.get())
            .expect("retry worker ownership is acknowledged");
        frame_pacing
            .note_worker_submit_exact(
                Some(retry_pacing_ticket),
                retry_token.get(),
                submitted_at.get(),
                NativeOutputPacingMode::PredictiveTriple,
            )
            .expect("same frame receives normal submitted pacing ownership");

        assert!(matches!(
            ledger.transaction(ready.transaction_id).unwrap().state(),
            OutputTransactionState::Submitted { token: actual, .. } if actual == retry_token
        ));
        assert_eq!(
            swapchain.pending_identity().map(|identity| identity.frame),
            Some(ready)
        );
        assert_eq!(
            scene_history.submitted_frame_id(retry_token.get()),
            Some(ready.frame_id)
        );
        assert_eq!(scene_history.submitted_frame_id(worker_token.get()), None);
        assert_eq!(
            scene_history.submitted_frame_id(prior_token.get()),
            Some(prior_identity.frame_id)
        );
        build_output_pipeline_snapshot_with_presented(
            output_generation,
            crtc_id,
            NativeOutputPacingMode::PredictiveTriple,
            2,
            &swapchain,
            &ledger,
            &arbiter,
            None,
            None,
            TripleCapability::Capable,
            PresentedPlaneSnapshot::legacy(None),
        )
        .expect("the re-planned frame continues through normal submission");
    }

    #[test]
    fn validation_base_invalidated_replan_hands_active_pacing_owner_to_ready() {
        let output_generation = 2;
        let crtc_id = 205;
        let mut swapchain = ready_swapchain();
        let ready = swapchain.ready_identity().expect("physical READY frame");
        let ready_at = MonotonicTimestampNs::new(17);
        let mut ledger = OutputTransactionLedger::with_capacities(8, 16);
        insert_composited_for_generation_at(
            &mut ledger,
            ready,
            ready.slot,
            42,
            output_generation,
            ready_at,
        );
        let kind = AtomicCommitKind::CompositedPrimary {
            transaction_id: ready.transaction_id,
            frame_id: ready.frame_id,
            framebuffer_id: 42,
        };
        let mut arbiter = AtomicCommitArbiter::new();
        let mut frame_pacing = NativeFramePacing::from_env();
        frame_pacing.queue_visual(10, ready.render_generation);
        frame_pacing
            .note_render_started(NativeOutputPacingMode::ReactiveDouble, false)
            .expect("ACTIVE-origin pacing render starts");
        frame_pacing
            .bind_physical_output_frame(ready)
            .expect("ACTIVE pacing owner binds to the physical frame");
        let pacing_ticket = frame_pacing
            .reserve_worker_submission(false)
            .expect("ACTIVE-origin worker reservation")
            .expect("ACTIVE-origin worker ticket");
        let mut scene_history = NativeSceneHistory::new(scene_snapshot_for_identity(ready));
        assert!(scene_history.replace_ready(scene_snapshot_for_identity(ready)));
        let mut frame_scheduler = NativeFrameScheduler::new(60, 0);
        frame_scheduler.note_ready_frame(ready.reservation.fixed_target());
        frame_scheduler.consume_ready_frame();

        let worker_token = token(2061);
        let queued_at = MonotonicTimestampNs::new(30);
        let (submission_fence, _) = swapchain
            .take_ready_for_worker(worker_token, queued_at)
            .expect("physical READY moves to WORKER_QUEUED");
        ledger
            .mark_queued(ready.transaction_id, output_generation, queued_at)
            .expect("transaction moves to Queued");
        arbiter
            .reserve_worker_queued(
                worker_token,
                output_generation,
                crtc_id,
                kind,
                queued_at.get(),
            )
            .expect("Atomic arbiter owns the worker token");
        scene_history
            .queue_submission_or_error(worker_token.get())
            .expect("scene moves to the worker token");

        let output_epoch = oblivion_one::native::OutputEpochId::new(output_generation).unwrap();
        let request = super::super::cycle::ExplicitWorkerReplanRequest {
            output_id: ready.output_id,
            output_epoch,
            crtc_id,
            transaction_id: ready.transaction_id,
            token: worker_token,
            kind,
            frame_id: ready.frame_id,
            framebuffer_id: 42,
            reservation: ready.reservation,
            queued_at,
            ready_submit: false,
            pacing_ticket: Some(pacing_ticket),
            submission_fence_available: true,
        };
        let validated = super::super::cycle::preflight_explicit_worker_replan(
            &swapchain,
            request,
            &scene_history,
            &frame_pacing,
            &frame_scheduler,
            &arbiter,
            &ledger,
        )
        .expect("ACTIVE-origin ownership preflight succeeds");
        let mut submission_fence = Some(submission_fence);
        let mut cursor_owner = None;
        super::super::cycle::restore_explicit_worker_replan(
            validated,
            &mut swapchain,
            &mut submission_fence,
            &mut cursor_owner,
            &mut scene_history,
            &mut frame_pacing,
            &mut frame_scheduler,
            &mut arbiter,
            &mut ledger,
            queued_at.get(),
        )
        .expect("ACTIVE-origin frame returns through production rollback");

        assert_eq!(swapchain.ready_identity(), Some(ready));
        assert_eq!(frame_pacing.active, None);
        assert_eq!(frame_pacing.active_physical_identity(), None);
        assert_eq!(frame_pacing.ready, Some(pacing_ticket.frame_id()));
        assert_eq!(frame_pacing.unsubmitted_physical_identity(), Some(ready));
        assert!(!frame_pacing.worker_reservation_present());
        assert!(!frame_pacing.ready_worker_submission_reserved());
        assert!(frame_scheduler.ready_frame_queued());
        assert_eq!(
            scene_history.ready_frame_identity(),
            Some((ready.frame_id, ready.render_generation))
        );
        assert_eq!(
            ledger.transaction(ready.transaction_id).unwrap().state(),
            OutputTransactionState::Ready { ready_at }
        );
        let retry = frame_pacing
            .reserve_worker_submission(true)
            .expect("returned frame accepts a READY-origin worker ticket")
            .expect("replacement READY ticket");
        assert_eq!(retry.physical_identity(), Some(ready));
    }

    #[test]
    fn ready_transaction_missing_from_ledger_is_rejected() {
        let swapchain = ready_swapchain();
        assert!(matches!(
            build_output_pipeline_snapshot(
                1,
                NativeOutputPacingMode::PredictiveTriple,
                &swapchain,
                &OutputTransactionLedger::new(),
                &AtomicCommitArbiter::new(),
                None,
                None,
                TripleCapability::Capable,
                None,
            ),
            Err(PipelineSnapshotError::MissingTransaction {
                owner: "prepared_ready",
                ..
            })
        ));
    }

    #[test]
    fn ready_slot_mismatch_between_ledger_and_swapchain_is_rejected() {
        let swapchain = ready_swapchain();
        let ready = swapchain.ready_identity().unwrap();
        let mut ledger = OutputTransactionLedger::new();
        insert_composited(&mut ledger, ready, OutputSlotId::new(2).unwrap(), 42);

        assert!(matches!(
            build_output_pipeline_snapshot(
                1,
                NativeOutputPacingMode::PredictiveTriple,
                &swapchain,
                &ledger,
                &AtomicCommitArbiter::new(),
                None,
                None,
                TripleCapability::Capable,
                None,
            ),
            Err(PipelineSnapshotError::IdentityMismatch {
                owner: "prepared_ready",
                field: "ready_identity",
                ..
            })
        ));
    }

    #[test]
    fn arbiter_token_mismatch_with_submitted_ledger_is_rejected() {
        let mut ledger = OutputTransactionLedger::new();
        let id = insert_cursor(&mut ledger);
        ledger
            .mark_submitted(id, token(2), MonotonicTimestampNs::new(1))
            .unwrap();
        let mut arbiter = AtomicCommitArbiter::new();
        arbiter
            .reserve(
                token(1),
                1,
                7,
                AtomicCommitKind::PlaneDelta {
                    transaction_id: id,
                    cursor_epoch: 7,
                    framebuffer_id: Some(90),
                },
                1,
            )
            .unwrap();

        assert_eq!(
            build_output_pipeline_snapshot(
                1,
                NativeOutputPacingMode::ReactiveDouble,
                &swapchain(),
                &ledger,
                &arbiter,
                None,
                None,
                TripleCapability::Capable,
                None,
            ),
            Err(PipelineSnapshotError::IdentityMismatch {
                owner: "kernel_submitted",
                field: "token",
                transaction_id: id,
            })
        );
    }

    #[test]
    fn terminal_transaction_still_owned_by_worker_is_rejected() {
        let mut ledger = OutputTransactionLedger::new();
        let id = insert_cursor(&mut ledger);
        ledger
            .mark_queued(id, 1, MonotonicTimestampNs::new(1))
            .unwrap();
        ledger
            .mark_failed(
                id,
                OutputTransactionFailureStage::KmsSubmit,
                MonotonicTimestampNs::new(2),
            )
            .unwrap();
        let mut arbiter = AtomicCommitArbiter::new();
        arbiter
            .reserve_worker_queued(
                token(1),
                1,
                7,
                AtomicCommitKind::PlaneDelta {
                    transaction_id: id,
                    cursor_epoch: 7,
                    framebuffer_id: Some(90),
                },
                1,
            )
            .unwrap();

        assert_eq!(
            build_output_pipeline_snapshot(
                1,
                NativeOutputPacingMode::ReactiveDouble,
                &swapchain(),
                &ledger,
                &arbiter,
                None,
                None,
                TripleCapability::Capable,
                None,
            ),
            Err(PipelineSnapshotError::TerminalTransactionOwnsResource {
                owner: "worker_queued_next",
                transaction_id: id,
            })
        );
    }

    #[test]
    fn direct_transaction_incorrectly_owning_output_slot_is_rejected() {
        let mut swapchain = ready_swapchain();
        let ready = swapchain.ready_identity().unwrap();
        let pageflip = token(1);
        let (_fence, _) = swapchain
            .take_ready_for_worker(pageflip, MonotonicTimestampNs::new(1))
            .unwrap();
        let key = direct_key();
        let mut ledger = OutputTransactionLedger::new();
        ledger
            .insert(
                OutputTransaction::direct(
                    ledger.output_id(),
                    ready.transaction_id,
                    1,
                    MonotonicTimestampNs::new(0),
                    ready.fixed_target().expect("test ready identity is bound"),
                    NativeOutputPacingMode::PredictiveTriple,
                    ready.frame_id,
                    key,
                    42,
                    None,
                    frame_batch(ready.frame_id),
                    9,
                    OutputReleasePlan::Pageflip,
                )
                .unwrap(),
            )
            .unwrap();
        ledger
            .mark_queued(ready.transaction_id, 1, MonotonicTimestampNs::new(1))
            .unwrap();
        let mut arbiter = AtomicCommitArbiter::new();
        arbiter
            .reserve_worker_queued(
                pageflip,
                1,
                7,
                AtomicCommitKind::DirectPrimary {
                    transaction_id: ready.transaction_id,
                    direct_token: pageflip,
                    framebuffer_id: 42,
                },
                1,
            )
            .unwrap();

        assert_eq!(
            build_output_pipeline_snapshot(
                1,
                NativeOutputPacingMode::PredictiveTriple,
                &swapchain,
                &ledger,
                &arbiter,
                None,
                None,
                TripleCapability::Capable,
                None,
            ),
            Err(PipelineSnapshotError::UnexpectedSwapchainRole {
                owner: "worker_queued_next",
                transaction_id: ready.transaction_id,
            })
        );
    }

    #[test]
    fn exact_kernel_submission_and_current_mapping_are_validated() {
        let mut swapchain = ready_swapchain();
        let ready = swapchain.ready_identity().unwrap();
        let mut ledger = OutputTransactionLedger::new();
        insert_composited(&mut ledger, ready, ready.slot, 42);
        let pageflip = token(11);
        swapchain.submit_ready(pageflip, None).unwrap();
        ledger
            .mark_submitted(ready.transaction_id, pageflip, MonotonicTimestampNs::new(1))
            .unwrap();
        let mut arbiter = AtomicCommitArbiter::new();
        arbiter
            .reserve(
                pageflip,
                1,
                7,
                AtomicCommitKind::CompositedPrimary {
                    transaction_id: ready.transaction_id,
                    frame_id: ready.frame_id,
                    framebuffer_id: 42,
                },
                1,
            )
            .unwrap();

        let submitted = build_output_pipeline_snapshot(
            1,
            NativeOutputPacingMode::PredictiveTriple,
            &swapchain,
            &ledger,
            &arbiter,
            None,
            None,
            TripleCapability::Capable,
            None,
        )
        .unwrap();
        assert_eq!(
            submitted.kernel_submitted.unwrap().kind,
            PipelineCommitKind::CompositedPrimary {
                transaction_id: ready.transaction_id,
                frame_id: ready.frame_id,
                slot: ready.slot,
                framebuffer_id: 42,
            }
        );

        swapchain.complete_pageflip(pageflip, 1).unwrap();
        arbiter.complete(pageflip, 1, 7);
        ledger
            .mark_presented(
                ready.transaction_id,
                pageflip,
                1,
                MonotonicTimestampNs::new(2),
                Some(1),
            )
            .unwrap();
        let current = PresentedPrimaryState::Composed {
            transaction_id: ready.transaction_id,
            token: pageflip,
            pageflip:
                crate::native_output::presentation::plane::PlanePageflipIdentity::from_pageflip(
                    pageflip, 1, 7,
                ),
            slot: ready.slot,
            framebuffer_id: 42,
            pool_generation: 1,
            presentation_serial: 1,
        };
        let confirmed = build_output_pipeline_snapshot(
            1,
            NativeOutputPacingMode::ReactiveDouble,
            &swapchain,
            &ledger,
            &arbiter,
            Some(current),
            None,
            TripleCapability::Capable,
            None,
        )
        .unwrap();
        assert_eq!(confirmed.presented_planes.primary, Some(current));
    }

    #[derive(Clone, Copy)]
    enum ComposedMismatch {
        Slot,
        Framebuffer,
        PoolGeneration,
        PresentationSerial,
        OutputGeneration,
        Crtc,
        Bundle,
    }

    fn composed_mismatch(
        current: PresentedPrimaryState,
        mismatch: ComposedMismatch,
    ) -> (PresentedPrimaryState, &'static str) {
        let PresentedPrimaryState::Composed {
            transaction_id,
            token,
            pageflip,
            slot,
            framebuffer_id,
            pool_generation,
            presentation_serial,
        } = current
        else {
            unreachable!();
        };
        let other_slot = if slot == OutputSlotId::new(0).unwrap() {
            OutputSlotId::new(1).unwrap()
        } else {
            OutputSlotId::new(0).unwrap()
        };
        let (pageflip, slot, framebuffer_id, pool_generation, presentation_serial, field) =
            match mismatch {
                ComposedMismatch::Slot => (
                    pageflip,
                    other_slot,
                    framebuffer_id,
                    pool_generation,
                    presentation_serial,
                    "slot",
                ),
                ComposedMismatch::Framebuffer => (
                    pageflip,
                    slot,
                    framebuffer_id + 1,
                    pool_generation,
                    presentation_serial,
                    "framebuffer_id",
                ),
                ComposedMismatch::PoolGeneration => (
                    pageflip,
                    slot,
                    framebuffer_id,
                    pool_generation + 1,
                    presentation_serial,
                    "pool_generation",
                ),
                ComposedMismatch::PresentationSerial => (
                    pageflip,
                    slot,
                    framebuffer_id,
                    pool_generation,
                    presentation_serial + 1,
                    "presentation_serial",
                ),
                ComposedMismatch::OutputGeneration => (
                    crate::native_output::presentation::plane::PlanePageflipIdentity::from_pageflip(
                        token, 2, 7,
                    ),
                    slot,
                    framebuffer_id,
                    pool_generation,
                    presentation_serial,
                    "output_generation",
                ),
                ComposedMismatch::Crtc => (
                    crate::native_output::presentation::plane::PlanePageflipIdentity::from_pageflip(
                        token, 1, 8,
                    ),
                    slot,
                    framebuffer_id,
                    pool_generation,
                    presentation_serial,
                    "crtc_id",
                ),
                ComposedMismatch::Bundle => (
                    crate::native_output::presentation::plane::PlanePageflipIdentity {
                        bundle_id:
                            crate::native_output::presentation::plane::KmsCommitBundleId::new(
                                NonZeroU64::new(99).unwrap(),
                            ),
                        ..pageflip
                    },
                    slot,
                    framebuffer_id,
                    pool_generation,
                    presentation_serial,
                    "bundle_id",
                ),
            };
        (
            composed_primary(
                transaction_id,
                token,
                pageflip,
                slot,
                framebuffer_id,
                pool_generation,
                presentation_serial,
            ),
            field,
        )
    }

    #[test]
    fn presented_composed_primary_rejects_physical_identity_mismatches() {
        let (swapchain, ledger, arbiter, current) = completed_composed_fixture(8);
        for mismatch in [
            ComposedMismatch::Slot,
            ComposedMismatch::Framebuffer,
            ComposedMismatch::PoolGeneration,
            ComposedMismatch::PresentationSerial,
            ComposedMismatch::OutputGeneration,
            ComposedMismatch::Crtc,
            ComposedMismatch::Bundle,
        ] {
            let (invalid, field) = composed_mismatch(current, mismatch);
            assert_presented_primary_mismatch(&swapchain, &ledger, &arbiter, invalid, field);
        }
    }

    #[test]
    fn presented_composed_primary_survives_origin_history_eviction() {
        let (swapchain, mut ledger, arbiter, current) = completed_composed_fixture(1);
        let unrelated = insert_cursor_with_id(&mut ledger, transaction_id(2));
        ledger
            .mark_dropped(
                unrelated,
                OutputTransactionDropReason::NoVisualChange,
                MonotonicTimestampNs::new(3),
            )
            .unwrap();
        assert!(
            ledger
                .transaction_including_terminal(current.transaction_id())
                .is_none()
        );

        let snapshot = build_output_pipeline_snapshot(
            1,
            NativeOutputPacingMode::ReactiveDouble,
            &swapchain,
            &ledger,
            &arbiter,
            Some(current),
            None,
            TripleCapability::Capable,
            None,
        )
        .expect("a physically current primary must not depend on history");
        assert_eq!(snapshot.presented_planes.primary, Some(current));
    }

    #[test]
    fn presented_composed_primary_survives_cursor_plane_churn() {
        let (swapchain, mut ledger, arbiter, current) = completed_composed_fixture(2);
        for value in 2..=12 {
            let unrelated = insert_cursor_with_id(&mut ledger, transaction_id(value));
            ledger
                .mark_dropped(
                    unrelated,
                    OutputTransactionDropReason::NoVisualChange,
                    MonotonicTimestampNs::new(value),
                )
                .unwrap();
        }
        assert!(
            ledger
                .transaction_including_terminal(current.transaction_id())
                .is_none()
        );

        let snapshot = build_output_pipeline_snapshot(
            1,
            NativeOutputPacingMode::ReactiveDouble,
            &swapchain,
            &ledger,
            &arbiter,
            Some(current),
            None,
            TripleCapability::Capable,
            None,
        )
        .expect("cursor churn must not invalidate the physically current primary");
        assert_eq!(snapshot.presented_planes.primary, Some(current));
    }

    #[test]
    fn session_recovery_rebase_retires_primary_and_advances_revision() {
        let (swapchain, ledger, arbiter, current) = completed_composed_fixture(1);
        let mut presented = PresentedPlaneSnapshot::legacy(Some(current));
        let cursor = PresentedPlaneSnapshot::legacy(None).cursor;
        let revision_before = presented.revision;

        assert!(
            build_output_pipeline_snapshot_with_presented(
                1,
                7,
                NativeOutputPacingMode::ReactiveDouble,
                1,
                &swapchain,
                &ledger,
                &arbiter,
                None,
                None,
                TripleCapability::Capable,
                presented,
            )
            .is_ok()
        );

        presented.rebase_after_session_recovery(cursor);

        assert_eq!(presented.primary, None);
        assert_eq!(presented.cursor, cursor);
        assert_ne!(presented.revision, revision_before);
        assert_eq!(current.pageflip_identity().output_epoch.get(), 1);
        assert!(
            build_output_pipeline_snapshot_with_presented(
                2,
                7,
                NativeOutputPacingMode::ReactiveDouble,
                1,
                &swapchain,
                &ledger,
                &arbiter,
                None,
                None,
                TripleCapability::Capable,
                presented,
            )
            .is_ok()
        );
    }

    #[test]
    fn stale_g1_primary_is_rejected_at_the_g2_boundary() {
        let (swapchain, ledger, arbiter, current) = completed_composed_fixture(1);
        assert_eq!(
            build_output_pipeline_snapshot_with_presented(
                2,
                7,
                NativeOutputPacingMode::ReactiveDouble,
                1,
                &swapchain,
                &ledger,
                &arbiter,
                None,
                None,
                TripleCapability::Capable,
                PresentedPlaneSnapshot::legacy(Some(current)),
            ),
            Err(PipelineSnapshotError::IdentityMismatch {
                owner: "current_composed",
                field: "output_generation",
                transaction_id: current.transaction_id(),
            })
        );
    }

    #[test]
    fn first_real_g2_pageflip_restores_exact_primary_provenance() {
        let (swapchain, ledger, _arbiter, current) =
            completed_composed_fixture_for_generation(1, 2);
        let arbiter = AtomicCommitArbiter::new();
        let identity = current.pageflip_identity();
        let mut presented = PresentedPlaneSnapshot::legacy(None);

        assert!(presented.promote_bundle(identity, identity, Some(current), None));

        let snapshot = build_output_pipeline_snapshot_with_presented(
            2,
            7,
            NativeOutputPacingMode::ReactiveDouble,
            1,
            &swapchain,
            &ledger,
            &arbiter,
            None,
            None,
            TripleCapability::Capable,
            presented,
        )
        .expect("the first genuine G2 pageflip must establish valid provenance");

        assert_eq!(snapshot.presented_planes.primary, Some(current));
        assert_eq!(current.pageflip_identity().output_epoch.get(), 2);
        assert_eq!(current.pageflip_identity().crtc_id, 7);
    }

    #[test]
    fn repeated_session_recovery_retires_every_previous_primary() {
        let (_, _, _, current) = completed_composed_fixture(1);
        let mut presented = PresentedPlaneSnapshot::legacy(Some(current));
        let revision_g1 = presented.revision;
        let hidden = PresentedPlaneSnapshot::legacy(None).cursor;

        presented.rebase_after_session_recovery(hidden);
        let revision_g2 = presented.revision;
        presented.rebase_after_session_recovery(hidden);

        assert_eq!(presented.primary, None);
        assert!(revision_g2 > revision_g1);
        assert!(presented.revision > revision_g2);
    }

    #[test]
    fn direct_primary_is_retired_without_rewriting_its_g1_identity() {
        let token = token(19);
        let identity =
            crate::native_output::presentation::plane::PlanePageflipIdentity::from_pageflip(
                token, 1, 7,
            );
        let key = direct_key();
        let direct = PresentedPrimaryState::Direct {
            transaction_id: transaction_id(19),
            token,
            pageflip: identity,
            surface_id: 9,
            key,
            framebuffer_id: 42,
        };
        let mut presented = PresentedPlaneSnapshot::legacy(Some(direct));
        let hidden = PresentedPlaneSnapshot::legacy(None).cursor;

        presented.rebase_after_session_recovery(hidden);

        assert_eq!(presented.primary, None);
        assert_eq!(direct.pageflip_identity().output_epoch.get(), 1);
        assert_eq!(direct.pageflip_identity().token, token);
    }
}
