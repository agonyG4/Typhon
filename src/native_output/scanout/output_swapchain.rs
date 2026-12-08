use std::{
    io,
    os::fd::{AsRawFd, OwnedFd, RawFd},
};

#[cfg(test)]
use std::num::NonZeroU64;

use oblivion_one::compositor::{CompositorFrameBatchId, SurfaceDamagePresentation};
#[cfg(test)]
use oblivion_one::native::adaptive_buffering::DeferredO1BindingOrigin;
use oblivion_one::native::adaptive_buffering::{
    DeferredO1BindingTimingEvidence, FenceTimestampQuality,
};
use oblivion_one::native::buffering::O1AdmissionObservation;
use oblivion_one::native::kms::{FramebufferId, PageFlipToken};
use oblivion_one::native::presentation_deadline::PresentationTargetReason;
use oblivion_one::native::presentation_deadline::{
    MonotonicTimestampNs, PresentationTarget, PrimaryRefreshClaim,
};
use oblivion_one::native::scheduler::NativeOutputPacingMode;

use crate::egl_renderer::{EglSceneFrameCommit, native_fence::NativeRenderFence};
use crate::native_output::OutputTransactionId;
use crate::native_output::output::{CursorFramebufferPin, NativeCursorImageKey};
use crate::native_output::presentation::plane::CursorRevision;
#[cfg(test)]
use crate::native_output::presentation::transaction::O1PrepareIntent;
use crate::native_output::presentation::transaction::{
    FramePresentationReservation, O1PredecessorAnchor,
};
use crate::native_output::presentation::{
    kms_timing::{KmsPresentationTiming, KmsSubmitWindow},
    plane::{CursorRevealTraceSnapshot, FrozenPrimaryCursorPlan},
    plane_policy::CursorCapabilityKey,
};
use oblivion_one::core::OutputId;
use oblivion_one::native::buffering::PresentationOpportunityFrontier;

pub(crate) const EXPLICIT_OUTPUT_SLOT_CAPACITY: usize = 3;
const SUSPENDED_OUTPUT_SLOT_CAPACITY: usize = EXPLICIT_OUTPUT_SLOT_CAPACITY - 1;

pub(crate) const fn output_slot_linear_payload_bytes(width: u32, height: u32) -> u64 {
    (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(4)
}

pub(crate) const fn output_pool_linear_payload_bytes(width: u32, height: u32) -> u64 {
    output_slot_linear_payload_bytes(width, height)
        .saturating_mul(EXPLICIT_OUTPUT_SLOT_CAPACITY as u64)
}

pub(crate) const fn incremental_third_slot_linear_payload_bytes(width: u32, height: u32) -> u64 {
    output_slot_linear_payload_bytes(width, height)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct OutputSlotId(u8);

impl OutputSlotId {
    pub(crate) const fn new(value: u8) -> Option<Self> {
        if value < EXPLICIT_OUTPUT_SLOT_CAPACITY as u8 {
            Some(Self(value))
        } else {
            None
        }
    }

    pub(crate) const fn get(self) -> u8 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputSlotSet {
    slots: [OutputSlotId; EXPLICIT_OUTPUT_SLOT_CAPACITY],
}

impl OutputSlotSet {
    pub(crate) fn new(slots: [OutputSlotId; EXPLICIT_OUTPUT_SLOT_CAPACITY]) -> io::Result<Self> {
        if slots[0] == slots[1] || slots[0] == slots[2] || slots[1] == slots[2] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "explicit output pool slot IDs must be unique",
            ));
        }
        Ok(Self { slots })
    }

    pub(crate) const fn capacity(self) -> usize {
        self.slots.len()
    }

    const fn contains(self, slot: OutputSlotId) -> bool {
        self.slots[0].0 == slot.0 || self.slots[1].0 == slot.0 || self.slots[2].0 == slot.0
    }

    fn iter(self) -> impl Iterator<Item = OutputSlotId> {
        self.slots.into_iter()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputSlotOwnership {
    slots: OutputSlotSet,
    current: OutputSlotId,
    pending: Option<OutputSlotId>,
    ready: Option<OutputSlotId>,
}

impl OutputSlotOwnership {
    pub(crate) fn from_presented_slots(
        slots: OutputSlotSet,
        current: Option<OutputSlotId>,
    ) -> io::Result<Self> {
        let current = current.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "explicit output swapchain requires a presented current slot",
            )
        })?;
        if !slots.contains(current) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "presented current slot does not belong to the explicit output pool",
            ));
        }
        Ok(Self {
            slots,
            current,
            pending: None,
            ready: None,
        })
    }

    pub(crate) fn set_pending(&mut self, slot: OutputSlotId) -> io::Result<()> {
        if self.pending.is_some() {
            return Err(io::Error::other("an output pageflip is already pending"));
        }
        self.ensure_free(slot)?;
        self.pending = Some(slot);
        Ok(())
    }

    pub(crate) fn set_ready(&mut self, slot: OutputSlotId) -> io::Result<()> {
        if self.ready.is_some() {
            return Err(io::Error::other("an output frame is already ready"));
        }
        self.ensure_free(slot)?;
        self.ready = Some(slot);
        Ok(())
    }

    fn ensure_free(&self, slot: OutputSlotId) -> io::Result<()> {
        if !self.slots.contains(slot) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output slot does not belong to the explicit output pool",
            ));
        }
        if slot == self.current || self.pending == Some(slot) || self.ready == Some(slot) {
            return Err(io::Error::other("output slot is already owned"));
        }
        Ok(())
    }
}

/// Fatal output ownership failures. Recoverable session ownership lives in `suspended`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum OutputQuarantineReason {
    PostDrawRenderFailure,
    RenderFenceExportFailure,
    AtomicSubmitFailure,
}

#[derive(Debug)]
pub(crate) struct QuarantinedOutputSlot {
    pub(crate) slot: OutputSlotId,
    pub(crate) pool_generation: u64,
    pub(crate) timing_fence: Option<OwnedFd>,
    pub(crate) reason: OutputQuarantineReason,
    abandoned_frame: Option<RenderedOutputFrame>,
}

#[derive(Debug)]
struct SuspendedOutputSlot {
    slot: OutputSlotId,
    pool_generation: u64,
    timing_fence: Option<OwnedFd>,
    abandoned_frame: Option<RenderedOutputFrame>,
}

#[derive(Debug)]
pub(crate) struct RenderedOutputFrame {
    pub(crate) overlay_plan: Option<Box<super::FrozenOverlayPlan>>,
    pub(crate) output_id: OutputId,
    pub(crate) id: u64,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) slot: OutputSlotId,
    pub(crate) framebuffer_id: FramebufferId,
    pub(crate) render_generation: u64,
    pub(crate) pool_generation: u64,
    pub(crate) reservation: FramePresentationReservation,
    pub(crate) presentation_timing: KmsPresentationTiming,
    pub(crate) render_fence: NativeRenderFence,
    pub(crate) fence_timing_evidence: Option<RenderFenceTimingEvidence>,
    pub(crate) scene_commit: EglSceneFrameCommit,
    pub(crate) surface_damage: SurfaceDamagePresentation,
    pub(crate) protocol_batch_id: CompositorFrameBatchId,
    pub(crate) composite_started_at: MonotonicTimestampNs,
    pub(crate) rendered_at: MonotonicTimestampNs,
    pub(crate) deferred_o1_binding_timing: Option<DeferredO1BindingTimingEvidence>,
    pub(crate) client_commit_ns: Option<u64>,
    pub(crate) callback_reaction_ns: Option<u64>,
    pub(crate) callback_admission_ns: Option<u64>,
    pub(crate) callback_surface_id: Option<u32>,
    pub(crate) hardware_cursor_surface_id: Option<u32>,
    pub(crate) cpu_prepass_duration_ns: u64,
    pub(crate) cpu_encode_duration_ns: u64,
    pub(crate) frozen_cursor_plan: FrozenPrimaryCursorPlan,
    pub(crate) frozen_cursor_plane_owner: Option<FrozenCursorPlaneOwner>,
    pub(crate) frozen_cursor_trace_reveal: Option<CursorRevealTraceSnapshot>,
    pub(crate) o1_admission: Option<O1AdmissionObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RenderFenceTimingEvidence {
    pub(crate) signaled_at: MonotonicTimestampNs,
    pub(crate) quality: FenceTimestampQuality,
    pub(crate) render_sample_recorded: bool,
}

impl RenderedOutputFrame {
    pub(crate) fn require_fixed_target(&self) -> io::Result<PresentationTarget> {
        match self.reservation {
            FramePresentationReservation::Fixed(target) => Ok(target),
            FramePresentationReservation::Variable(_) => Err(io::Error::other(
                "variable presentation is not active in the output runtime",
            )),
            FramePresentationReservation::DeferredO1(_)
            | FramePresentationReservation::DeferredVrr(_) => Err(io::Error::other(
                "deferred O1 frame must be bound before KMS submission",
            )),
        }
    }

    pub(crate) const fn fixed_submit_window(&self) -> Option<KmsSubmitWindow> {
        self.presentation_timing.fixed_submit_window()
    }

    pub(crate) fn require_fixed_submit_window(&self) -> io::Result<KmsSubmitWindow> {
        self.fixed_submit_window().ok_or_else(|| {
            io::Error::other("variable presentation timing is not active in the output runtime")
        })
    }

    pub(crate) const fn is_deferred_o1(&self) -> bool {
        self.reservation.is_deferred_o1()
    }

    fn validate_presentation_domain(&self) -> io::Result<()> {
        match (self.reservation, self.presentation_timing) {
            (
                FramePresentationReservation::Fixed(_)
                | FramePresentationReservation::DeferredO1(_),
                KmsPresentationTiming::Fixed(_),
            ) => Ok(()),
            (
                FramePresentationReservation::Variable(_)
                | FramePresentationReservation::DeferredVrr(_),
                KmsPresentationTiming::Variable { .. },
            ) => Ok(()),
            _ => Err(io::Error::other(
                "output frame reservation and KMS timing use different presentation domains",
            )),
        }
    }

    pub(crate) fn sample_fence_timing(
        &mut self,
        observed_at: MonotonicTimestampNs,
    ) -> io::Result<Option<RenderFenceTimingEvidence>> {
        if let Some(evidence) = self.fence_timing_evidence {
            return Ok(Some(evidence));
        }
        let Some((signaled_at, quality)) = self
            .render_fence
            .sample_timing_nonblocking(observed_at.get())?
        else {
            return Ok(None);
        };
        let evidence = RenderFenceTimingEvidence {
            signaled_at: MonotonicTimestampNs::new(signaled_at),
            quality,
            render_sample_recorded: false,
        };
        self.fence_timing_evidence = Some(evidence);
        Ok(Some(evidence))
    }

    /// Consume the timing notification once, but keep evidence for pageflip.
    pub(crate) fn take_unaccounted_fence_timing(
        &mut self,
        observed_at: MonotonicTimestampNs,
    ) -> io::Result<Option<RenderFenceTimingEvidence>> {
        if self
            .fence_timing_evidence
            .is_some_and(|evidence| evidence.render_sample_recorded)
        {
            return Ok(None);
        }
        let Some(evidence) = self.sample_fence_timing(observed_at)? else {
            return Ok(None);
        };
        self.mark_fence_timing_accounted();
        drop(self.render_fence.take_timing_fd());
        Ok(Some(evidence))
    }

    pub(crate) fn mark_fence_timing_accounted(&mut self) {
        if let Some(evidence) = &mut self.fence_timing_evidence {
            evidence.render_sample_recorded = true;
        }
    }
}

#[derive(Debug)]
pub(crate) struct FrozenCursorPlaneOwner {
    pub(crate) revision: CursorRevision,
    pub(crate) client_source_key: Option<NativeCursorImageKey>,
    pub(crate) capability_key: Option<CursorCapabilityKey>,
    pub(crate) pin: Option<CursorFramebufferPin>,
}

#[derive(Debug)]
pub(crate) struct SubmittedOutputFrame {
    pub(crate) frame: RenderedOutputFrame,
    pub(crate) token: PageFlipToken,
    pub(crate) worker_queued_at: Option<MonotonicTimestampNs>,
    pub(crate) submit_started_at: MonotonicTimestampNs,
    pub(crate) submit_returned_at: MonotonicTimestampNs,
    pub(crate) out_fence: Option<OwnedFd>,
}

#[derive(Debug)]
pub(crate) struct WorkerQueuedOutputFrame {
    pub(crate) frame: RenderedOutputFrame,
    pub(crate) token: PageFlipToken,
    pub(crate) queued_at: MonotonicTimestampNs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputFrameIdentitySnapshot {
    pub(crate) output_id: OutputId,
    pub(crate) frame_id: u64,
    pub(crate) protocol_batch_id: CompositorFrameBatchId,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) slot: OutputSlotId,
    pub(crate) framebuffer_id: FramebufferId,
    pub(crate) render_generation: u64,
    pub(crate) pool_generation: u64,
    pub(crate) reservation: FramePresentationReservation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputSwapchainRole {
    Current,
    WorkerQueued,
    KernelSubmitted,
    Ready,
    Rendering,
    Quarantined,
    Suspended { index: usize },
}

/// Structured explanation of a broken physical-slot ownership invariant.
/// Adaptive future-primary credit is intentionally not part of this type:
/// it limits new admission and cannot revoke ownership already in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutputSwapchainInvariantError {
    SlotOutsidePool {
        role: OutputSwapchainRole,
        slot: OutputSlotId,
    },
    SlotAliasing {
        slot: OutputSlotId,
        first_role: OutputSwapchainRole,
        second_role: OutputSwapchainRole,
    },
    OwnershipCapacityExceeded {
        owner_count: usize,
        capacity: usize,
    },
    MultiplePreparedFrames {
        ready_slot: OutputSlotId,
        rendering_slot: OutputSlotId,
    },
    RenderingReservationWithoutSlot,
    RenderingReservationGenerationMismatch {
        expected_pool_generation: u64,
        actual_generation: u64,
    },
    FuturePrimaryOwnershipExceeded {
        pending: bool,
        worker_queued: bool,
        prepared: bool,
    },
    FramePresentationDomainInvalid {
        role: OutputSwapchainRole,
        identity: OutputFrameIdentitySnapshot,
        cause: String,
    },
    FramePoolGenerationMismatch {
        role: OutputSwapchainRole,
        identity: OutputFrameIdentitySnapshot,
        expected_pool_generation: u64,
        actual_pool_generation: u64,
    },
    FrameTargetClaimInvalid {
        role: OutputSwapchainRole,
        identity: OutputFrameIdentitySnapshot,
        cause: String,
    },
    FrameTargetGenerationMismatch {
        role: OutputSwapchainRole,
        identity: OutputFrameIdentitySnapshot,
        pool_generation: u64,
        target_generation: u64,
        claim_generation: u64,
    },
    VariableOpportunityGenerationMismatch {
        role: OutputSwapchainRole,
        identity: OutputFrameIdentitySnapshot,
        expected_pool_generation: u64,
        actual_generation: u64,
    },
    SuspendedPoolGenerationMismatch {
        slot: OutputSlotId,
        expected_pool_generation: u64,
        actual_pool_generation: u64,
    },
    SuspendedFrameOwnerMismatch {
        slot: OutputSlotId,
        identity: OutputFrameIdentitySnapshot,
        expected_pool_generation: u64,
    },
    PresentationOpportunityFrontierInvalid {
        cause: String,
    },
    FutureClaimOrderInvalid {
        role: OutputSwapchainRole,
        identity: OutputFrameIdentitySnapshot,
        cause: String,
    },
}

impl std::fmt::Display for OutputSwapchainInvariantError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for OutputSwapchainInvariantError {}

impl OutputFrameIdentitySnapshot {
    pub(crate) const fn fixed_target(self) -> Option<PresentationTarget> {
        self.reservation.fixed_target()
    }

    pub(crate) fn require_fixed_target(self) -> io::Result<PresentationTarget> {
        match self.reservation {
            FramePresentationReservation::Fixed(target) => Ok(target),
            FramePresentationReservation::Variable(_) => Err(io::Error::other(
                "variable presentation is not active in the output runtime",
            )),
            FramePresentationReservation::DeferredO1(_)
            | FramePresentationReservation::DeferredVrr(_) => Err(io::Error::other(
                "deferred O1 frame must be bound before fixed target use",
            )),
        }
    }
}

/// Immutable identity of one physical output frame.
///
/// Presentation state, including the deferred O1 target, is deliberately
/// excluded: it may change while the same physical frame remains owned by
/// the output pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct OutputFrameKey {
    pub(crate) output_id: OutputId,
    pub(crate) frame_id: u64,
    pub(crate) protocol_batch_id: CompositorFrameBatchId,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) slot: OutputSlotId,
    pub(crate) framebuffer_id: FramebufferId,
    pub(crate) render_generation: u64,
    pub(crate) pool_generation: u64,
}

impl From<&OutputFrameIdentitySnapshot> for OutputFrameKey {
    fn from(snapshot: &OutputFrameIdentitySnapshot) -> Self {
        Self {
            output_id: snapshot.output_id,
            frame_id: snapshot.frame_id,
            protocol_batch_id: snapshot.protocol_batch_id,
            transaction_id: snapshot.transaction_id,
            slot: snapshot.slot,
            framebuffer_id: snapshot.framebuffer_id,
            render_generation: snapshot.render_generation,
            pool_generation: snapshot.pool_generation,
        }
    }
}

impl From<&RenderedOutputFrame> for OutputFrameKey {
    fn from(frame: &RenderedOutputFrame) -> Self {
        Self {
            output_id: frame.output_id,
            frame_id: frame.id,
            protocol_batch_id: frame.protocol_batch_id,
            transaction_id: frame.transaction_id,
            slot: frame.slot,
            framebuffer_id: frame.framebuffer_id,
            render_generation: frame.render_generation,
            pool_generation: frame.pool_generation,
        }
    }
}

impl From<&RenderedOutputFrame> for OutputFrameIdentitySnapshot {
    fn from(frame: &RenderedOutputFrame) -> Self {
        Self {
            output_id: frame.output_id,
            frame_id: frame.id,
            protocol_batch_id: frame.protocol_batch_id,
            transaction_id: frame.transaction_id,
            slot: frame.slot,
            framebuffer_id: frame.framebuffer_id,
            render_generation: frame.render_generation,
            pool_generation: frame.pool_generation,
            reservation: frame.reservation,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueuedOutputFrameIdentitySnapshot {
    pub(crate) frame: OutputFrameIdentitySnapshot,
    pub(crate) token: PageFlipToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreparedDeferredO1SwapchainBinding {
    expected_identity: OutputFrameIdentitySnapshot,
    transaction_id: OutputTransactionId,
    target: PresentationTarget,
    submit_window: KmsSubmitWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreparedReadyTargetSwapchainReplacement {
    expected_identity: OutputFrameIdentitySnapshot,
    expected_target: PresentationTarget,
    replacement_target: PresentationTarget,
    submit_window: KmsSubmitWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhysicalPrimaryClaimViolation {
    GenerationMismatch,
    Regression,
    VariableReservationNotActive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhysicalPrimaryClaimRevalidation {
    Valid,
    OvertakesReady {
        owner: OutputFrameIdentitySnapshot,
    },
    OvertakesWorkerQueued {
        owner: QueuedOutputFrameIdentitySnapshot,
    },
    Fatal(PhysicalPrimaryClaimViolation),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeferredO1BindingFailure {
    IdentityMismatch,
    GenerationMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeferredO1BindingReadiness {
    NotDeferred,
    WaitingForPredecessor,
    Bindable {
        predecessor: O1PredecessorAnchor,
        actual_claim: PrimaryRefreshClaim,
    },
    Stale(DeferredO1BindingFailure),
}

#[derive(Debug)]
pub(crate) struct CompletedOutputFrame {
    pub(crate) frame: RenderedOutputFrame,
    pub(crate) worker_queued_at: Option<MonotonicTimestampNs>,
    pub(crate) submit_started_at: MonotonicTimestampNs,
    pub(crate) submit_returned_at: MonotonicTimestampNs,
    pub(crate) old_current: OutputSlotId,
    pub(crate) new_current: OutputSlotId,
    pub(crate) presentation_serial: u64,
}

#[derive(Debug)]
pub(crate) struct AtomicOutputSwapchain {
    output_id: OutputId,
    slots: OutputSlotSet,
    pool_generation: u64,
    current: OutputSlotId,
    worker_queued: Option<WorkerQueuedOutputFrame>,
    pending: Option<SubmittedOutputFrame>,
    ready: Option<RenderedOutputFrame>,
    rendering: Option<OutputSlotId>,
    rendering_reservation: Option<FramePresentationReservation>,
    quarantine: Option<QuarantinedOutputSlot>,
    suspended: [Option<SuspendedOutputSlot>; SUSPENDED_OUTPUT_SLOT_CAPACITY],
    next_frame_id: u64,
    presentation_serial: u64,
    current_framebuffer_id: Option<FramebufferId>,
    last_presented_primary_claim: Option<PrimaryRefreshClaim>,
    last_presented_primary_anchor: Option<(O1PredecessorAnchor, PrimaryRefreshClaim)>,
    last_completed_primary_anchor: Option<O1PredecessorAnchor>,
    invariant_proof: std::cell::RefCell<Option<invariants::SwapchainInvariantProof>>,
}

fn poll_completion_fd(fd: RawFd, error_message: &str) -> io::Result<bool> {
    let mut pollfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let ready = unsafe { libc::poll(&mut pollfd, 1, 0) };
    if ready < 0 {
        return Err(io::Error::last_os_error());
    }
    if pollfd.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
        return Err(io::Error::other(error_message));
    }
    Ok(ready > 0 && pollfd.revents & (libc::POLLIN | libc::POLLHUP) != 0)
}

fn validate_strictly_later_target(
    earlier: PresentationTarget,
    later: PresentationTarget,
) -> io::Result<()> {
    validate_strictly_later_claim(earlier.physical_claim(), later.physical_claim())
}

fn validate_claim_before_reservation(
    earlier: PrimaryRefreshClaim,
    later: FramePresentationReservation,
) -> io::Result<()> {
    match later {
        FramePresentationReservation::Fixed(target) => {
            validate_strictly_later_claim(earlier, target.physical_claim())
        }
        FramePresentationReservation::Variable(reservation) => {
            if is_strictly_later_opportunity(
                earlier.opportunity_id(),
                reservation.opportunity().id(),
            ) {
                Ok(())
            } else {
                Err(io::Error::other(
                    "later variable output opportunity is not strictly ordered",
                ))
            }
        }
        FramePresentationReservation::DeferredO1(_)
        | FramePresentationReservation::DeferredVrr(_) => Ok(()),
    }
}

fn validate_strictly_later_reservation(
    earlier: FramePresentationReservation,
    later: FramePresentationReservation,
) -> io::Result<()> {
    if let (
        FramePresentationReservation::Fixed(earlier_target),
        FramePresentationReservation::Fixed(later_target),
    ) = (earlier, later)
    {
        return validate_strictly_later_target(earlier_target, later_target);
    }
    let (Some(earlier), Some(later)) = (
        earlier.physical_opportunity_id(),
        later.physical_opportunity_id(),
    ) else {
        return Ok(());
    };
    if is_strictly_later_opportunity(earlier, later) {
        Ok(())
    } else {
        Err(io::Error::other(
            "later output opportunity identity is not strictly ordered",
        ))
    }
}

fn is_strictly_later_opportunity(
    earlier: oblivion_one::native::buffering::PresentationOpportunityId,
    later: oblivion_one::native::buffering::PresentationOpportunityId,
) -> bool {
    earlier.clock_generation() == later.clock_generation() && later.sequence() > earlier.sequence()
}

fn validate_strictly_later_claim(
    earlier: PrimaryRefreshClaim,
    later: PrimaryRefreshClaim,
) -> io::Result<()> {
    if earlier.clock_generation != later.clock_generation
        || later.sequence <= earlier.sequence
        || later.presentation_time <= earlier.presentation_time
    {
        return Err(io::Error::other(
            "later output primary physical claim is not strictly ordered",
        ));
    }
    Ok(())
}

fn is_strictly_later_claim(earlier: PrimaryRefreshClaim, later: PrimaryRefreshClaim) -> bool {
    earlier.clock_generation == later.clock_generation
        && later.sequence > earlier.sequence
        && later.presentation_time > earlier.presentation_time
}

mod claim_validation;
mod frame_access;
mod invariants;
mod ownership;
mod ownership_helpers;
mod presentation;
mod recovery;
mod render_admission;
mod submission;
mod target_binding;

#[cfg(test)]
mod tests;
