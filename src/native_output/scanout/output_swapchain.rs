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
}

impl AtomicOutputSwapchain {
    #[cfg(test)]
    fn default_output_id() -> OutputId {
        OutputId::from_raw(1).expect("single native output identity is nonzero")
    }

    #[cfg(test)]
    pub(crate) fn from_presented_slots(
        slots: OutputSlotSet,
        current: OutputSlotId,
        pool_generation: u64,
    ) -> io::Result<Self> {
        Self::from_presented_slots_for_output(
            Self::default_output_id(),
            slots,
            current,
            pool_generation,
        )
    }

    pub(crate) fn from_presented_slots_for_output(
        output_id: OutputId,
        slots: OutputSlotSet,
        current: OutputSlotId,
        pool_generation: u64,
    ) -> io::Result<Self> {
        OutputSlotOwnership::from_presented_slots(slots, Some(current))?;
        Ok(Self {
            output_id,
            slots,
            pool_generation,
            current,
            worker_queued: None,
            pending: None,
            ready: None,
            rendering: None,
            rendering_reservation: None,
            quarantine: None,
            suspended: std::array::from_fn(|_| None),
            next_frame_id: 1,
            presentation_serial: 0,
            current_framebuffer_id: None,
            last_presented_primary_claim: None,
            last_presented_primary_anchor: None,
            last_completed_primary_anchor: None,
        })
    }

    pub(crate) fn acquire_render_slot(&mut self) -> io::Result<OutputSlotId> {
        self.acquire_render_slot_for(NativeOutputPacingMode::PredictiveTriple)
    }

    pub(crate) fn acquire_render_slot_for(
        &mut self,
        pacing_mode: NativeOutputPacingMode,
    ) -> io::Result<OutputSlotId> {
        self.acquire_render_slot_for_limit(
            u8::from(pacing_mode == NativeOutputPacingMode::PredictiveTriple) + 1,
        )
    }

    pub(crate) fn acquire_render_slot_for_limit(
        &mut self,
        future_primary_limit: u8,
    ) -> io::Result<OutputSlotId> {
        self.ensure_operational()?;
        if self.rendering.is_some() {
            return Err(io::Error::other("an output slot is already rendering"));
        }
        if self.ready.is_some() {
            return Err(io::Error::other("an output frame is already ready"));
        }
        if future_primary_limit < 2 && (self.pending.is_some() || self.worker_queued.is_some()) {
            return Err(io::Error::other(
                "future-primary limit cannot admit a new output slot while a primary commit is in flight",
            ));
        }
        let slot = self
            .slots
            .iter()
            .find(|slot| self.slot_is_free(*slot))
            .ok_or_else(|| io::Error::other("no explicit output slot is free"))?;
        self.rendering = Some(slot);
        Ok(slot)
    }

    pub(crate) fn acquire_render_slot_for_reservation(
        &mut self,
        future_primary_limit: u8,
        reservation: FramePresentationReservation,
    ) -> io::Result<OutputSlotId> {
        if let FramePresentationReservation::DeferredVrr(intent) = reservation {
            let expected = intent.predecessor();
            let pending_matches = self.pending_identity().is_some_and(|pending| {
                pending.frame.output_id == expected.output
                    && pending.frame.pool_generation == self.pool_generation
                    && pending.frame.transaction_id.get() == expected.transaction.get()
                    && pending.token == expected.token
                    && pending
                        .frame
                        .reservation
                        .variable()
                        .is_some_and(|v| v.opportunity().id() == expected.opportunity)
            });
            if future_primary_limit != 2
                || self.slot_capacity() != 3
                || self.worker_queued.is_some()
                || !pending_matches
                || expected.output_generation != self.pool_generation
            {
                return Err(io::Error::other(
                    "VRR preparation does not own an exact submitted predecessor",
                ));
            }
        }
        let slot = self.acquire_render_slot_for_limit(future_primary_limit)?;
        self.rendering_reservation = Some(reservation);
        Ok(slot)
    }

    pub(crate) fn render_target_available_for(&self, pacing_mode: NativeOutputPacingMode) -> bool {
        self.render_target_available_for_limit(
            u8::from(pacing_mode == NativeOutputPacingMode::PredictiveTriple) + 1,
        )
    }

    fn render_admission_open(&self, future_primary_limit: u8) -> bool {
        self.quarantine.is_none()
            && !self.has_suspended_ownership()
            && self.rendering.is_none()
            && self.ready.is_none()
            && !(future_primary_limit < 2
                && (self.pending.is_some() || self.worker_queued.is_some()))
    }

    pub(crate) fn render_target_available_for_limit(&self, future_primary_limit: u8) -> bool {
        self.render_admission_open(future_primary_limit)
            && self.slots.iter().any(|slot| self.slot_is_free(slot))
    }

    pub(crate) fn admissible_free_slot_count(&self, future_primary_limit: u8) -> usize {
        if self.render_admission_open(future_primary_limit) {
            self.free_slot_count()
        } else {
            0
        }
    }

    pub(crate) const fn next_frame_id(&self) -> u64 {
        self.next_frame_id
    }

    pub(crate) fn advance_external_frame_id(&mut self, frame_id: u64) -> io::Result<()> {
        if frame_id != self.next_frame_id {
            return Err(io::Error::other(
                "external frame identity does not match the output sequence",
            ));
        }
        self.next_frame_id = self
            .next_frame_id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("output frame ID overflow"))?;
        Ok(())
    }

    pub(crate) const fn pool_generation(&self) -> u64 {
        self.pool_generation
    }

    pub(crate) const fn output_id(&self) -> OutputId {
        self.output_id
    }

    pub(crate) const fn slot_capacity(&self) -> usize {
        self.slots.capacity()
    }

    pub(crate) fn cancel_render_before_gpu(&mut self, slot: OutputSlotId) -> io::Result<()> {
        if self.rendering != Some(slot) {
            return Err(io::Error::other(
                "cancelled output slot does not match active rendering ownership",
            ));
        }
        self.rendering = None;
        self.rendering_reservation = None;
        Ok(())
    }

    /// Release a rendering slot after GPU completion has been proven for an
    /// unpresented render. This must not be used before the renderer's work is
    /// complete: unlike `cancel_render_before_gpu`, GLES may have sampled
    /// client or scanout images before the render was abandoned.
    pub(crate) fn complete_unpresented_render(&mut self, slot: OutputSlotId) -> io::Result<()> {
        if self.rendering != Some(slot) {
            return Err(io::Error::other(
                "completed unpresented output slot does not match active rendering ownership",
            ));
        }
        // This transition creates no KMS ownership, advances no frame or
        // presentation serial, changes no buffer-age history, and leaves
        // ready/pending/worker ownership and fatal quarantine untouched.
        self.rendering = None;
        self.rendering_reservation = None;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn finish_render(
        &mut self,
        slot: OutputSlotId,
        render_generation: u64,
        render_fence: NativeRenderFence,
    ) -> io::Result<u64> {
        let now = MonotonicTimestampNs::new(self.next_frame_id);
        let target = PresentationTarget {
            sequence: self.next_frame_id,
            presentation_time: now,
            submit_not_before: now,
            render_start_deadline: now,
            refresh_interval: std::time::Duration::from_nanos(1),
            reason: PresentationTargetReason::ForcedValidation,
            clock_generation: self.pool_generation,
            estimated: true,
            predicted_unreachable: false,
            physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                sequence: self.next_frame_id,
                presentation_time: now,
                clock_generation: self.pool_generation,
            },
            selection_evidence: Default::default(),
        };
        static NEXT_TEST_SERVER: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let socket = format!(
            "typhon-output-swapchain-test-{}-{}",
            std::process::id(),
            NEXT_TEST_SERVER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let mut server = oblivion_one::compositor::OwnCompositorServer::bind(socket)
            .expect("test frame ownership server should bind");
        let protocol_batch_id = server.take_frame_batch_for_render(self.next_frame_id);
        self.finish_render_owned(RenderedOutputFrame {
            output_id: self.output_id,
            id: self.next_frame_id,
            transaction_id: OutputTransactionId::new(
                NonZeroU64::new(self.next_frame_id).expect("test transaction ID is nonzero"),
            ),
            slot,
            framebuffer_id: FramebufferId::new(42).expect("test framebuffer ID is nonzero"),
            render_generation,
            pool_generation: self.pool_generation,
            reservation: FramePresentationReservation::Fixed(target),
            presentation_timing: KmsPresentationTiming::Fixed(KmsSubmitWindow::try_new(
                target.presentation_time.get(),
                target.submit_not_before().get(),
                0,
                0,
            )
            .expect("test output frame has a reachable submit window")),
            render_fence,
            fence_timing_evidence: None,
            scene_commit: EglSceneFrameCommit::empty_for_test(),
            surface_damage: SurfaceDamagePresentation::default(),
            protocol_batch_id,
            composite_started_at: now,
            rendered_at: now,
            deferred_o1_binding_timing: None,
            client_commit_ns: None,
            callback_reaction_ns: None,
            callback_admission_ns: None,
            callback_surface_id: None,
            hardware_cursor_surface_id: None,
            cpu_prepass_duration_ns: 0,
            cpu_encode_duration_ns: 0,
            frozen_cursor_plan: FrozenPrimaryCursorPlan {
                delivery: crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden,
                primary_presentation:
                    crate::native_output::presentation::plane::FrozenPrimaryCursorPresentation::Preserve,
                cursor_test_policy:
                    crate::native_output::presentation::plane::FrozenCursorTestPolicy::Skip,
            },
            frozen_cursor_plane_owner: None,
            frozen_cursor_trace_reveal: None,
            o1_admission: None,
        })
    }

    pub(crate) fn finish_render_owned(&mut self, frame: RenderedOutputFrame) -> io::Result<u64> {
        self.ensure_operational()?;
        if self.rendering != Some(frame.slot) {
            return Err(io::Error::other(
                "finished output slot does not match active rendering ownership",
            ));
        }
        if self.ready.is_some() {
            return Err(io::Error::other("an output frame is already ready"));
        }
        if frame.id != self.next_frame_id || frame.pool_generation != self.pool_generation {
            return Err(io::Error::other(
                "rendered output frame identity does not match the swapchain",
            ));
        }
        if frame.output_id != self.output_id {
            return Err(io::Error::other(
                "rendered output frame belongs to another logical output",
            ));
        }
        if let Some(reservation) = self.rendering_reservation
            && !frame.reservation.is_deferred_o1()
            && reservation != frame.reservation
        {
            return Err(io::Error::other(
                "rendered output frame changed its prepared presentation reservation",
            ));
        }
        if matches!(
            frame.reservation,
            FramePresentationReservation::DeferredVrr(_)
        ) && self.rendering_reservation != Some(frame.reservation)
        {
            return Err(io::Error::other(
                "deferred VRR frame has no matching render admission",
            ));
        }
        frame.validate_presentation_domain()?;
        if !frame.reservation.is_deferred_o1() {
            self.validate_later_primary_reservation(frame.reservation)?;
        }
        let frame_id = frame.id;
        let next_frame_id = self
            .next_frame_id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("output frame ID overflow"))?;
        self.next_frame_id = next_frame_id;
        self.rendering = None;
        self.rendering_reservation = None;
        self.ready = Some(frame);
        Ok(frame_id)
    }

    pub(crate) fn ready_cursor_plan(&self) -> Option<FrozenPrimaryCursorPlan> {
        self.ready.as_ref().map(|frame| frame.frozen_cursor_plan)
    }

    pub(crate) fn ready_cursor_plane_owner(&self) -> Option<&FrozenCursorPlaneOwner> {
        self.ready
            .as_ref()
            .and_then(|frame| frame.frozen_cursor_plane_owner.as_ref())
    }

    pub(crate) fn ready_cursor_trace_reveal(&self) -> Option<CursorRevealTraceSnapshot> {
        self.ready
            .as_ref()
            .and_then(|frame| frame.frozen_cursor_trace_reveal)
    }

    #[cfg(test)]
    pub(crate) fn set_ready_cursor_trace_reveal_for_test(
        &mut self,
        snapshot: Option<CursorRevealTraceSnapshot>,
    ) -> io::Result<()> {
        self.ready
            .as_mut()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?
            .frozen_cursor_trace_reveal = snapshot;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn prepare_ready_for_test(
        &mut self,
        slot: OutputSlotId,
        render_fence: NativeRenderFence,
        frozen_cursor_plan: FrozenPrimaryCursorPlan,
        frozen_cursor_plane_owner: Option<FrozenCursorPlaneOwner>,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.rendering != Some(slot) || self.ready.is_some() {
            return Err(io::Error::other("test ready frame ownership mismatch"));
        }
        let now = MonotonicTimestampNs::new(self.next_frame_id);
        let frame_id = self.next_frame_id;
        self.next_frame_id = self
            .next_frame_id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("test output frame ID overflow"))?;
        self.rendering = None;
        self.rendering_reservation = None;
        self.ready = Some(RenderedOutputFrame {
            output_id: self.output_id,
            id: frame_id,
            transaction_id: OutputTransactionId::new(
                std::num::NonZeroU64::new(frame_id).expect("test transaction ID is nonzero"),
            ),
            slot,
            framebuffer_id: FramebufferId::new(42).expect("test framebuffer ID is nonzero"),
            render_generation: 1,
            pool_generation: self.pool_generation,
            reservation: FramePresentationReservation::Fixed(PresentationTarget {
                sequence: frame_id,
                presentation_time: now,
                submit_not_before: now,
                render_start_deadline: now,
                refresh_interval: std::time::Duration::from_nanos(1),
                reason: PresentationTargetReason::ForcedValidation,
                clock_generation: self.pool_generation,
                estimated: true,
                predicted_unreachable: false,
                physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                    sequence: frame_id,
                    presentation_time: now,
                    clock_generation: self.pool_generation,
                },
                selection_evidence: Default::default(),
            }),
            presentation_timing: KmsPresentationTiming::Fixed(
                KmsSubmitWindow::try_new(now.get(), now.get(), 0, 0)
                    .expect("test ready frame has a reachable submit window"),
            ),
            render_fence,
            fence_timing_evidence: None,
            scene_commit: EglSceneFrameCommit::empty_for_test(),
            surface_damage: SurfaceDamagePresentation::default(),
            protocol_batch_id: CompositorFrameBatchId::new(
                std::num::NonZeroU64::new(frame_id).expect("test batch ID is nonzero"),
            ),
            composite_started_at: now,
            rendered_at: now,
            deferred_o1_binding_timing: None,
            client_commit_ns: None,
            callback_reaction_ns: None,
            callback_admission_ns: None,
            callback_surface_id: None,
            hardware_cursor_surface_id: None,
            cpu_prepass_duration_ns: 0,
            cpu_encode_duration_ns: 0,
            frozen_cursor_plan,
            frozen_cursor_plane_owner,
            frozen_cursor_trace_reveal: None,
            o1_admission: None,
        });
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_ready_variable_presentation_for_test(
        &mut self,
        reservation: crate::native_output::presentation::transaction::VariablePresentationReservation,
        presentation_timing: KmsPresentationTiming,
    ) -> io::Result<()> {
        if !matches!(presentation_timing, KmsPresentationTiming::Variable { .. }) {
            return Err(io::Error::other(
                "test Variable reservation requires Variable KMS timing",
            ));
        }
        let ready = self
            .ready
            .as_mut()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?;
        ready.reservation = FramePresentationReservation::Variable(reservation);
        ready.presentation_timing = presentation_timing;
        Ok(())
    }

    pub(crate) fn submit_ready(
        &mut self,
        token: PageFlipToken,
        out_fence: Option<OwnedFd>,
    ) -> io::Result<()> {
        self.submit_ready_timed(
            token,
            out_fence,
            MonotonicTimestampNs::new(0),
            MonotonicTimestampNs::new(0),
        )
    }

    pub(crate) fn submit_ready_timed(
        &mut self,
        token: PageFlipToken,
        out_fence: Option<OwnedFd>,
        submit_started_at: MonotonicTimestampNs,
        submit_returned_at: MonotonicTimestampNs,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.pending.is_some() {
            return Err(io::Error::other("an output pageflip is already pending"));
        }
        let frame = self.take_ready_for_submission()?;
        self.submission_succeeded(
            frame,
            token,
            out_fence,
            submit_started_at,
            submit_returned_at,
        )
    }

    pub(crate) fn take_ready_for_worker(
        &mut self,
        token: PageFlipToken,
        queued_at: MonotonicTimestampNs,
    ) -> io::Result<(OwnedFd, Option<FrozenCursorPlaneOwner>)> {
        self.ensure_operational()?;
        if self.worker_queued.is_some() {
            return Err(io::Error::other(
                "an output Atomic commit is already owned by the worker",
            ));
        }
        let ready = self
            .ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?;
        self.validate_worker_queued_frame(ready)?;
        let mut frame = self
            .ready
            .take()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?;
        let fence = match frame.render_fence.take_submission_fd() {
            Ok(fence) => fence,
            Err(error) => {
                self.ready = Some(frame);
                return Err(error);
            }
        };
        self.worker_queued = Some(WorkerQueuedOutputFrame {
            frame,
            token,
            queued_at,
        });
        // The FD is returned separately so the caller can move it into the
        // cross-thread job while this holder retains all EGL/GBM ownership.
        let owner = self
            .worker_queued
            .as_mut()
            .and_then(|queued| queued.frame.frozen_cursor_plane_owner.take());
        Ok((fence, owner))
    }

    pub(crate) fn worker_queued_cursor_trace_reveal(&self) -> Option<CursorRevealTraceSnapshot> {
        self.worker_queued
            .as_ref()
            .and_then(|queued| queued.frame.frozen_cursor_trace_reveal)
    }

    pub(crate) fn store_worker_queued(
        &mut self,
        queued: WorkerQueuedOutputFrame,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.worker_queued.is_some() {
            return Err(io::Error::other(
                "an output Atomic commit is already owned by the worker",
            ));
        }
        self.validate_worker_queued_frame(&queued.frame)?;
        self.worker_queued = Some(queued);
        Ok(())
    }

    pub(crate) fn promote_worker_queued(
        &mut self,
        token: PageFlipToken,
        out_fence: Option<OwnedFd>,
        submit_started_at: MonotonicTimestampNs,
        submit_returned_at: MonotonicTimestampNs,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.pending.is_some() {
            return Err(io::Error::other(
                "worker success arrived while an output pageflip is already pending",
            ));
        }
        let queued = self
            .worker_queued
            .take()
            .ok_or_else(|| io::Error::other("worker success arrived without queued output"))?;
        if queued.token != token {
            self.worker_queued = Some(queued);
            return Err(io::Error::other(
                "worker success token mismatches queued output",
            ));
        }
        if queued.frame.pool_generation != self.pool_generation {
            self.worker_queued = Some(queued);
            return Err(io::Error::other(
                "worker success output frame belongs to an old pool generation",
            ));
        }
        self.pending = Some(SubmittedOutputFrame {
            frame: queued.frame,
            token,
            worker_queued_at: Some(queued.queued_at),
            submit_started_at,
            submit_returned_at,
            out_fence,
        });
        Ok(())
    }

    pub(crate) fn return_worker_queued_for_replan(
        &mut self,
        token: PageFlipToken,
        submission_fence: &mut Option<OwnedFd>,
        cursor_owner: &mut Option<FrozenCursorPlaneOwner>,
    ) -> io::Result<bool> {
        let Some(queued) = self.worker_queued.as_ref() else {
            return Ok(false);
        };
        let expected_identity = (&queued.frame).into();
        self.validate_worker_queued_for_replan(
            token,
            expected_identity,
            submission_fence.is_some(),
        )?;
        let mut queued = self
            .worker_queued
            .take()
            .expect("worker was observed above");
        if let Err(error) = queued
            .frame
            .render_fence
            .restore_submission_fd(submission_fence)
        {
            self.worker_queued = Some(queued);
            return Err(error);
        }
        queued.frame.frozen_cursor_plane_owner = cursor_owner.take();
        self.ready = Some(queued.frame);
        Ok(true)
    }

    pub(crate) fn validate_worker_queued_for_replan(
        &self,
        token: PageFlipToken,
        expected_identity: OutputFrameIdentitySnapshot,
        submission_fence_available: bool,
    ) -> io::Result<()> {
        if self.quarantine.is_some() {
            return Err(io::Error::other(
                "cannot re-plan an output while a slot is quarantined",
            ));
        }
        if self.ready.is_some() {
            return Err(io::Error::other(
                "cannot return worker output while another frame is ready",
            ));
        }
        let queued = self
            .worker_queued
            .as_ref()
            .ok_or_else(|| io::Error::other("re-planned worker output has no queued owner"))?;
        if queued.token != token {
            return Err(io::Error::other(
                "re-planned worker output token does not match queued ownership",
            ));
        }
        let current_identity: OutputFrameIdentitySnapshot = (&queued.frame).into();
        if current_identity != expected_identity {
            return Err(io::Error::other(
                "re-planned worker output identity does not match queued ownership",
            ));
        }
        if queued.frame.pool_generation != self.pool_generation {
            return Err(io::Error::other(
                "re-planned worker output frame belongs to an old pool generation",
            ));
        }
        if queued.frame.frozen_cursor_plane_owner.is_some() {
            return Err(io::Error::other(
                "re-planned worker output frame already owns a frozen cursor",
            ));
        }
        if !submission_fence_available {
            return Err(io::Error::other(
                "re-planned worker output is missing its input fence",
            ));
        }
        self.ensure_suspendable()?;
        if self.suspended_slot_id(queued.frame.slot).is_some() {
            return Err(io::Error::other(
                "re-planned worker output slot is already suspend-owned",
            ));
        }
        self.empty_suspended_slot_index()?;
        Ok(())
    }

    pub(crate) fn fail_worker_queued(
        &mut self,
        token: PageFlipToken,
    ) -> io::Result<RenderedOutputFrame> {
        let queued = self
            .worker_queued
            .take()
            .ok_or_else(|| io::Error::other("worker failure arrived without queued output"))?;
        if queued.token != token {
            self.worker_queued = Some(queued);
            return Err(io::Error::other(
                "worker failure token mismatches queued output",
            ));
        }
        let mut frame = queued.frame;
        let timing_fence = frame.render_fence.take_timing_fd();
        self.quarantine_slot(
            frame.slot,
            timing_fence,
            OutputQuarantineReason::AtomicSubmitFailure,
            None,
        )?;
        Ok(frame)
    }

    pub(crate) fn take_ready_for_submission(&mut self) -> io::Result<RenderedOutputFrame> {
        self.ensure_operational()?;
        if self.pending.is_some() || self.worker_queued.is_some() {
            return Err(io::Error::other(
                "an output Atomic commit is already owned by the worker or kernel",
            ));
        }
        let ready = self
            .ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?;
        self.validate_ready_frame_for_submission(ready)?;
        self.ready
            .take()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))
    }

    pub(crate) fn submission_succeeded(
        &mut self,
        frame: RenderedOutputFrame,
        token: PageFlipToken,
        out_fence: Option<OwnedFd>,
        submit_started_at: MonotonicTimestampNs,
        submit_returned_at: MonotonicTimestampNs,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.pending.is_some()
            || self.worker_queued.is_some()
            || frame.pool_generation != self.pool_generation
        {
            return Err(io::Error::other(
                "submitted output frame does not match available pending ownership",
            ));
        }
        self.validate_ready_frame_for_submission(&frame)?;
        self.pending = Some(SubmittedOutputFrame {
            frame,
            token,
            worker_queued_at: None,
            submit_started_at,
            submit_returned_at,
            out_fence,
        });
        Ok(())
    }

    pub(crate) fn submission_failed(
        &mut self,
        mut frame: RenderedOutputFrame,
    ) -> io::Result<RenderedOutputFrame> {
        if self.quarantine.is_some() {
            return Err(io::Error::other("an output slot is already quarantined"));
        }
        let timing_fence = frame.render_fence.take_timing_fd();
        self.quarantine_slot(
            frame.slot,
            timing_fence,
            OutputQuarantineReason::AtomicSubmitFailure,
            None,
        )?;
        Ok(frame)
    }

    pub(crate) fn suspend_failed_submission(
        &mut self,
        mut frame: RenderedOutputFrame,
        completion_fence: &mut Option<OwnedFd>,
    ) -> io::Result<()> {
        self.ensure_suspendable()?;
        if self.suspended_slot_id(frame.slot).is_some() {
            return Err(io::Error::other(
                "failed output slot is already owned by suspended output",
            ));
        }
        let suspended_index = self.empty_suspended_slot_index()?;
        let timing_fence = frame.render_fence.take_timing_fd();
        let timing_fence = if timing_fence.is_some() {
            let _ = completion_fence.take();
            timing_fence
        } else {
            completion_fence.take()
        };
        self.suspend_owned_slot(suspended_index, frame.slot, timing_fence, frame);
        Ok(())
    }

    pub(crate) fn atomic_submit_failed(&mut self) -> io::Result<OutputSlotId> {
        if self.quarantine.is_some() {
            return Err(io::Error::other("an output slot is already quarantined"));
        }
        let mut frame = self
            .ready
            .take()
            .ok_or_else(|| io::Error::other("no ready frame exists for failed Atomic submit"))?;
        let timing_fence = frame.render_fence.take_timing_fd();
        let slot = frame.slot;
        self.quarantine_slot(
            slot,
            timing_fence,
            OutputQuarantineReason::AtomicSubmitFailure,
            None,
        )?;
        Ok(slot)
    }

    pub(crate) fn quarantine_rendering(
        &mut self,
        timing_fence: Option<OwnedFd>,
        reason: OutputQuarantineReason,
    ) -> io::Result<OutputSlotId> {
        if self.quarantine.is_some() {
            return Err(io::Error::other("an output slot is already quarantined"));
        }
        let slot = self
            .rendering
            .take()
            .ok_or_else(|| io::Error::other("no rendering slot exists to quarantine"))?;
        self.quarantine_slot(slot, timing_fence, reason, None)?;
        Ok(slot)
    }

    pub(crate) fn suspend_abandon_ready(&mut self) -> io::Result<bool> {
        self.ensure_suspendable()?;
        if self.ready.is_none() {
            return Ok(false);
        }
        self.validate_suspend_abandon_ready()?;
        let ready = self.ready.as_ref().expect("ready frame was preflighted");
        let slot = ready.slot;
        let suspended_index = self.empty_suspended_slot_index()?;
        let mut frame = self.ready.take().expect("ready was observed above");
        let timing_fence = frame.render_fence.take_timing_fd();
        self.suspend_owned_slot(suspended_index, slot, timing_fence, frame);
        Ok(true)
    }

    pub(crate) fn validate_suspend_abandon_ready(&self) -> io::Result<()> {
        self.ensure_suspendable()?;
        let ready = self.ready.as_ref().ok_or_else(|| {
            io::Error::other("no ready frame exists for reconfiguration retirement")
        })?;
        if self.suspended_slot_id(ready.slot).is_some() {
            return Err(io::Error::other(
                "output slot is already owned by suspended output",
            ));
        }
        self.empty_suspended_slot_index()?;
        Ok(())
    }

    pub(crate) fn suspend_abandon_worker_queued(
        &mut self,
        token: PageFlipToken,
    ) -> io::Result<bool> {
        let mut no_completion_fence = None;
        self.suspend_abandon_worker_queued_with_completion_fence(token, &mut no_completion_fence)
    }

    pub(crate) fn suspend_abandon_worker_queued_with_completion_fence(
        &mut self,
        token: PageFlipToken,
        completion_fence: &mut Option<OwnedFd>,
    ) -> io::Result<bool> {
        self.ensure_suspendable()?;
        let Some(queued) = self.worker_queued.as_ref() else {
            return Ok(false);
        };
        if queued.token != token {
            return Err(io::Error::other(
                "suspended worker output token does not match queued ownership",
            ));
        }
        if self.suspended_slot_id(queued.frame.slot).is_some() {
            return Err(io::Error::other(
                "output slot is already owned by suspended output",
            ));
        }
        let suspended_index = self.empty_suspended_slot_index()?;
        let mut queued = self
            .worker_queued
            .take()
            .expect("worker was observed above");
        let timing_fence = queued.frame.render_fence.take_timing_fd();
        let timing_fence = if timing_fence.is_some() {
            let _ = completion_fence.take();
            timing_fence
        } else {
            completion_fence.take()
        };
        self.suspend_owned_slot(
            suspended_index,
            queued.frame.slot,
            timing_fence,
            queued.frame,
        );
        Ok(true)
    }

    pub(crate) fn restore_worker_queued_submission_fence(
        &mut self,
        token: PageFlipToken,
        submission_fence: &mut Option<OwnedFd>,
    ) -> io::Result<()> {
        let queued = self
            .worker_queued
            .as_mut()
            .ok_or_else(|| io::Error::other("worker fence returned without queued output"))?;
        if queued.token != token {
            return Err(io::Error::other(
                "returned worker fence token mismatches queued output",
            ));
        }
        queued
            .frame
            .render_fence
            .restore_submission_fd(submission_fence)
    }

    /// Move all rendered frames that cannot participate in the next session
    /// generation into bounded suspend ownership in one preflighted operation.
    pub(crate) fn suspend_abandon_future_frames(&mut self) -> io::Result<()> {
        self.ensure_suspendable()?;
        let required =
            usize::from(self.worker_queued.is_some()) + usize::from(self.ready.is_some());
        let available = self
            .suspended
            .iter()
            .filter(|entry| entry.is_none())
            .count();
        if available < required {
            return Err(io::Error::other(
                "suspended output ownership exceeds explicit pool capacity",
            ));
        }
        if let Some(token) = self.worker_queued_token() {
            self.suspend_abandon_worker_queued(token)?;
        }
        if self.ready.is_some() {
            self.suspend_abandon_ready()?;
        }
        Ok(())
    }

    pub(crate) fn suspended_fences_signaled(&self) -> io::Result<bool> {
        self.suspended
            .iter()
            .flatten()
            .try_fold(true, |all_signaled, suspended| {
                let signaled = self.suspended_slot_fence_signaled(suspended)?;
                Ok(all_signaled && signaled)
            })
    }

    pub(crate) fn recover_suspended_frames_if_signaled(
        &mut self,
        mut retire_frame: impl FnMut(RenderedOutputFrame),
    ) -> io::Result<bool> {
        if !self.has_suspended_ownership() || !self.suspended_fences_signaled()? {
            return Ok(false);
        }
        while let Some(frame) = self.take_suspended_frame() {
            retire_frame(frame);
        }
        self.recover_suspended_slot(true)?;
        Ok(true)
    }

    pub(crate) fn pending_fence_signaled(&self) -> io::Result<bool> {
        let Some(pending) = self.pending.as_ref() else {
            return Ok(true);
        };
        if let Some(timing_fence) = pending.frame.render_fence.timing_fd() {
            return poll_completion_fd(
                timing_fence.as_raw_fd(),
                "pending output render fence reported poll failure",
            );
        }
        if let Some(out_fence) = pending.out_fence.as_ref() {
            return poll_completion_fd(
                out_fence.as_raw_fd(),
                "pending output KMS out-fence reported poll failure",
            );
        }
        Err(io::Error::other(
            "pending output frame has no completion proof",
        ))
    }

    pub(crate) fn pending_fence_fd(&self) -> io::Result<Option<RawFd>> {
        if self.pending_fence_signaled()? {
            return Ok(None);
        }
        Ok(self.pending.as_ref().and_then(|pending| {
            pending
                .frame
                .render_fence
                .timing_fd()
                .map(AsRawFd::as_raw_fd)
                .or_else(|| pending.out_fence.as_ref().map(AsRawFd::as_raw_fd))
        }))
    }

    pub(crate) fn suspended_fence_fd(&self) -> io::Result<Option<RawFd>> {
        for suspended in self.suspended.iter().flatten() {
            if !self.suspended_slot_fence_signaled(suspended)? {
                return Ok(suspended
                    .timing_fence
                    .as_ref()
                    .map(AsRawFd::as_raw_fd)
                    .or_else(|| {
                        suspended
                            .abandoned_frame
                            .as_ref()
                            .and_then(|frame| frame.render_fence.readiness_fd())
                            .map(AsRawFd::as_raw_fd)
                    }));
            }
        }
        self.pending_fence_fd()
    }

    pub(crate) fn has_suspended_frame(&self) -> bool {
        self.suspended
            .iter()
            .flatten()
            .any(|suspended| suspended.abandoned_frame.is_some())
    }

    pub(crate) fn contains_suspended_frame(&self, expected: OutputFrameIdentitySnapshot) -> bool {
        self.suspended.iter().flatten().any(|suspended| {
            suspended
                .abandoned_frame
                .as_ref()
                .is_some_and(|frame| OutputFrameIdentitySnapshot::from(frame) == expected)
        })
    }

    pub(crate) fn retire_pending_after_recovery(&mut self) -> Option<RenderedOutputFrame> {
        self.pending.take().map(|submitted| submitted.frame)
    }

    pub(crate) fn take_suspended_frame(&mut self) -> Option<RenderedOutputFrame> {
        self.suspended
            .iter_mut()
            .flatten()
            .find_map(|suspended| suspended.abandoned_frame.take())
    }

    pub(crate) fn rebind_pool_generation(&mut self, pool_generation: u64) -> io::Result<()> {
        if self.worker_queued.is_some()
            || self.pending.is_some()
            || self.ready.is_some()
            || self.rendering.is_some()
            || self.quarantine.is_some()
            || self.has_suspended_ownership()
        {
            return Err(io::Error::other(
                "output pool generation cannot change while a non-current slot is owned",
            ));
        }
        self.pool_generation = pool_generation;
        self.last_presented_primary_claim = None;
        self.last_presented_primary_anchor = None;
        self.last_completed_primary_anchor = None;
        Ok(())
    }

    pub(crate) fn recover_suspended_slot(&mut self, fence_signaled: bool) -> io::Result<()> {
        if self.quarantine.is_some() {
            return Err(io::Error::other(
                "fatal output quarantine cannot recover to normal operation",
            ));
        }
        if !fence_signaled || !self.suspended_fences_signaled()? {
            return Err(io::Error::other(
                "suspended output slot render fence is not signaled",
            ));
        }
        if self
            .suspended
            .iter()
            .flatten()
            .any(|suspended| suspended.abandoned_frame.is_some())
        {
            return Err(io::Error::other(
                "suspended output frame release ownership has not been retired",
            ));
        }
        for suspended in &mut self.suspended {
            *suspended = None;
        }
        Ok(())
    }

    pub(crate) fn complete_pageflip(
        &mut self,
        token: PageFlipToken,
        pool_generation: u64,
    ) -> io::Result<CompletedOutputFrame> {
        if self.is_poisoned() {
            return Err(io::Error::other(
                "fatal output quarantine blocks pageflip completion",
            ));
        }
        if pool_generation != self.pool_generation {
            return Err(io::Error::other("stale output pool generation pageflip"));
        }
        let pending = self
            .pending
            .as_ref()
            .ok_or_else(|| io::Error::other("pageflip arrived without a pending output frame"))?;
        if pending.frame.pool_generation != pool_generation || pending.token != token {
            return Err(io::Error::other("mismatched output pageflip token"));
        }
        let pending = self.pending.take().expect("pending was checked above");
        let old_current = self.current;
        self.current = pending.frame.slot;
        self.current_framebuffer_id = Some(pending.frame.framebuffer_id);
        self.last_completed_primary_anchor = Some(O1PredecessorAnchor {
            frame_id: pending.frame.id,
            transaction_id: pending.frame.transaction_id,
            token: pending.token,
            pool_generation: pending.frame.pool_generation,
        });
        self.presentation_serial = self
            .presentation_serial
            .checked_add(1)
            .ok_or_else(|| io::Error::other("output presentation serial overflow"))?;
        Ok(CompletedOutputFrame {
            submit_started_at: pending.submit_started_at,
            submit_returned_at: pending.submit_returned_at,
            frame: pending.frame,
            worker_queued_at: pending.worker_queued_at,
            old_current,
            new_current: self.current,
            presentation_serial: self.presentation_serial,
        })
    }

    /// Record the phase actually consumed by the primary pageflip.  The
    /// planned claim remains immutable on the frame; a late physical pageflip
    /// can therefore invalidate a successor without silently retargeting it.
    pub(crate) fn note_physical_primary_presentation(
        &mut self,
        claim: PrimaryRefreshClaim,
    ) -> io::Result<()> {
        match self.revalidate_physical_primary_presentation(claim) {
            PhysicalPrimaryClaimRevalidation::Valid => {
                self.last_presented_primary_claim = Some(claim);
                self.last_presented_primary_anchor = self
                    .last_completed_primary_anchor
                    .take()
                    .map(|anchor| (anchor, claim));
                Ok(())
            }
            PhysicalPrimaryClaimRevalidation::OvertakesReady { .. }
            | PhysicalPrimaryClaimRevalidation::OvertakesWorkerQueued { .. } => Err(
                io::Error::other("physical primary claim overtakes a future primary owner"),
            ),
            PhysicalPrimaryClaimRevalidation::Fatal(violation) => Err(io::Error::other(format!(
                "physical primary claim violation: {violation:?}"
            ))),
        }
    }

    pub(crate) fn revalidate_physical_primary_presentation(
        &self,
        claim: PrimaryRefreshClaim,
    ) -> PhysicalPrimaryClaimRevalidation {
        if claim.clock_generation != self.pool_generation {
            return PhysicalPrimaryClaimRevalidation::Fatal(
                PhysicalPrimaryClaimViolation::GenerationMismatch,
            );
        }
        if let Some(last_presented) = self.last_presented_primary_claim
            && !is_strictly_later_claim(last_presented, claim)
        {
            return PhysicalPrimaryClaimRevalidation::Fatal(
                PhysicalPrimaryClaimViolation::Regression,
            );
        }
        if let Some(worker) = &self.worker_queued {
            match worker.frame.reservation {
                FramePresentationReservation::Fixed(target)
                    if !is_strictly_later_claim(claim, target.physical_claim()) =>
                {
                    return PhysicalPrimaryClaimRevalidation::OvertakesWorkerQueued {
                        owner: QueuedOutputFrameIdentitySnapshot {
                            frame: (&worker.frame).into(),
                            token: worker.token,
                        },
                    };
                }
                FramePresentationReservation::Variable(reservation)
                    if !is_strictly_later_opportunity(
                        claim.opportunity_id(),
                        reservation.opportunity().id(),
                    ) =>
                {
                    return PhysicalPrimaryClaimRevalidation::OvertakesWorkerQueued {
                        owner: QueuedOutputFrameIdentitySnapshot {
                            frame: (&worker.frame).into(),
                            token: worker.token,
                        },
                    };
                }
                FramePresentationReservation::Fixed(_)
                | FramePresentationReservation::Variable(_)
                | FramePresentationReservation::DeferredO1(_)
                | FramePresentationReservation::DeferredVrr(_) => {}
            }
        }
        if let Some(ready) = &self.ready {
            match ready.reservation {
                FramePresentationReservation::Fixed(target)
                    if !is_strictly_later_claim(claim, target.physical_claim()) =>
                {
                    return PhysicalPrimaryClaimRevalidation::OvertakesReady {
                        owner: ready.into(),
                    };
                }
                FramePresentationReservation::Variable(reservation)
                    if !is_strictly_later_opportunity(
                        claim.opportunity_id(),
                        reservation.opportunity().id(),
                    ) =>
                {
                    return PhysicalPrimaryClaimRevalidation::OvertakesReady {
                        owner: ready.into(),
                    };
                }
                FramePresentationReservation::Fixed(_)
                | FramePresentationReservation::Variable(_)
                | FramePresentationReservation::DeferredO1(_)
                | FramePresentationReservation::DeferredVrr(_) => {}
            }
        }
        PhysicalPrimaryClaimRevalidation::Valid
    }

    pub(crate) const fn last_presented_primary_claim(&self) -> Option<PrimaryRefreshClaim> {
        self.last_presented_primary_claim
    }

    pub(crate) const fn last_presented_primary_anchor(
        &self,
    ) -> Option<(O1PredecessorAnchor, PrimaryRefreshClaim)> {
        self.last_presented_primary_anchor
    }

    pub(crate) const fn current(&self) -> OutputSlotId {
        self.current
    }

    pub(crate) const fn contains_slot(&self, slot: OutputSlotId) -> bool {
        self.slots.contains(slot)
    }

    pub(crate) const fn presentation_serial(&self) -> u64 {
        self.presentation_serial
    }

    pub(crate) const fn current_framebuffer_id(&self) -> Option<FramebufferId> {
        self.current_framebuffer_id
    }

    pub(crate) fn set_current_framebuffer_id(&mut self, framebuffer_id: FramebufferId) {
        self.current_framebuffer_id = Some(framebuffer_id);
    }

    pub(crate) fn pending_slot(&self) -> Option<OutputSlotId> {
        self.pending.as_ref().map(|pending| pending.frame.slot)
    }

    pub(crate) fn worker_queued_slot(&self) -> Option<OutputSlotId> {
        self.worker_queued.as_ref().map(|queued| queued.frame.slot)
    }

    pub(crate) fn worker_queued_token(&self) -> Option<PageFlipToken> {
        self.worker_queued.as_ref().map(|queued| queued.token)
    }

    pub(crate) fn pending_token(&self) -> Option<PageFlipToken> {
        self.pending.as_ref().map(|pending| pending.token)
    }

    pub(crate) fn pending_fixed_target(&self) -> io::Result<Option<PresentationTarget>> {
        Ok(self
            .pending
            .as_ref()
            .and_then(|pending| pending.frame.reservation.fixed_target()))
    }

    pub(crate) fn latest_future_fixed_target(&self) -> io::Result<Option<PresentationTarget>> {
        if let Some(queued) = &self.worker_queued {
            return Ok(queued.frame.reservation.fixed_target());
        }
        self.pending_fixed_target()
    }

    pub(crate) fn deferred_o1_predecessor(&self) -> Option<O1PredecessorAnchor> {
        self.worker_queued
            .as_ref()
            .map(|queued| O1PredecessorAnchor {
                frame_id: queued.frame.id,
                transaction_id: queued.frame.transaction_id,
                token: queued.token,
                pool_generation: queued.frame.pool_generation,
            })
            .or_else(|| {
                self.pending.as_ref().map(|pending| O1PredecessorAnchor {
                    frame_id: pending.frame.id,
                    transaction_id: pending.frame.transaction_id,
                    token: pending.token,
                    pool_generation: pending.frame.pool_generation,
                })
            })
    }

    pub(crate) fn ready_is_deferred_o1(&self) -> bool {
        self.ready
            .as_ref()
            .is_some_and(RenderedOutputFrame::is_deferred_o1)
    }

    pub(crate) fn pending_identity(&self) -> Option<QueuedOutputFrameIdentitySnapshot> {
        self.pending
            .as_ref()
            .map(|pending| QueuedOutputFrameIdentitySnapshot {
                frame: (&pending.frame).into(),
                token: pending.token,
            })
    }

    pub(crate) fn worker_queued_identity(&self) -> Option<QueuedOutputFrameIdentitySnapshot> {
        self.worker_queued
            .as_ref()
            .map(|queued| QueuedOutputFrameIdentitySnapshot {
                frame: (&queued.frame).into(),
                token: queued.token,
            })
    }

    pub(crate) fn ready_identity(&self) -> Option<OutputFrameIdentitySnapshot> {
        self.ready.as_ref().map(Into::into)
    }

    pub(crate) fn ready_render_timestamps(
        &self,
    ) -> Option<(MonotonicTimestampNs, MonotonicTimestampNs)> {
        self.ready
            .as_ref()
            .map(|frame| (frame.composite_started_at, frame.rendered_at))
    }

    pub(crate) fn ready_presentation_timing(&self) -> Option<KmsPresentationTiming> {
        self.ready.as_ref().map(|frame| frame.presentation_timing)
    }

    pub(crate) fn validate_ready_target_replacement(
        &self,
        transaction_id: OutputTransactionId,
        expected: PresentationTarget,
        replacement: PresentationTarget,
    ) -> io::Result<()> {
        let ready = self
            .ready
            .as_ref()
            .ok_or_else(|| io::Error::other("ready target replacement has no ready frame"))?;
        if ready.transaction_id != transaction_id
            || ready.reservation != FramePresentationReservation::Fixed(expected)
            || !expected.is_binding()
            || !replacement.is_binding()
        {
            return Err(io::Error::other(
                "ready target replacement identity does not match the ready frame",
            ));
        }
        if replacement.physical_claim().sequence >= expected.physical_claim().sequence
            || replacement.physical_claim().presentation_time
                >= expected.physical_claim().presentation_time
        {
            return Err(io::Error::other(
                "ready target replacement is not an earlier physical opportunity",
            ));
        }
        self.validate_later_primary_target(replacement)
    }

    pub(crate) fn replace_ready_target(
        &mut self,
        transaction_id: OutputTransactionId,
        expected: PresentationTarget,
        replacement: PresentationTarget,
        submit_window: KmsSubmitWindow,
    ) -> io::Result<()> {
        let expected_identity = self
            .ready_identity()
            .ok_or_else(|| io::Error::other("ready target replacement has no ready frame"))?;
        if expected_identity.transaction_id != transaction_id {
            return Err(io::Error::other(
                "ready target replacement identity does not match the ready frame",
            ));
        }
        let prepared = self.prepare_ready_target_replacement(
            expected_identity,
            expected,
            replacement,
            submit_window,
        )?;
        self.commit_prepared_ready_target_replacement(prepared);
        Ok(())
    }

    pub(crate) fn prepare_ready_target_replacement(
        &self,
        expected_identity: OutputFrameIdentitySnapshot,
        expected: PresentationTarget,
        replacement: PresentationTarget,
        submit_window: KmsSubmitWindow,
    ) -> io::Result<PreparedReadyTargetSwapchainReplacement> {
        if self.ready_identity() != Some(expected_identity) {
            return Err(io::Error::other(
                "ready physical identity changed before target replacement",
            ));
        }
        self.validate_ready_target_replacement(
            expected_identity.transaction_id,
            expected,
            replacement,
        )?;
        if submit_window.target_presentation_ns() != replacement.presentation_time.get() {
            return Err(io::Error::other(
                "ready target replacement submit window belongs to another target",
            ));
        }
        Ok(PreparedReadyTargetSwapchainReplacement {
            expected_identity,
            expected_target: expected,
            replacement_target: replacement,
            submit_window,
        })
    }

    pub(crate) fn commit_prepared_ready_target_replacement(
        &mut self,
        prepared: PreparedReadyTargetSwapchainReplacement,
    ) {
        let ready = self
            .ready
            .as_mut()
            .expect("preflighted READY target frame remains ready");
        debug_assert_eq!(
            OutputFrameIdentitySnapshot::from(&*ready),
            prepared.expected_identity
        );
        debug_assert_eq!(
            ready.transaction_id,
            prepared.expected_identity.transaction_id
        );
        debug_assert_eq!(
            ready.reservation,
            FramePresentationReservation::Fixed(prepared.expected_target)
        );
        ready.reservation = FramePresentationReservation::Fixed(prepared.replacement_target);
        ready.presentation_timing = KmsPresentationTiming::Fixed(prepared.submit_window);
    }

    pub(crate) fn deferred_o1_binding_failure(
        &self,
        output_generation: u64,
    ) -> Option<DeferredO1BindingFailure> {
        match self.deferred_o1_binding_readiness(output_generation) {
            DeferredO1BindingReadiness::Stale(failure) => Some(failure),
            DeferredO1BindingReadiness::NotDeferred
            | DeferredO1BindingReadiness::WaitingForPredecessor
            | DeferredO1BindingReadiness::Bindable { .. } => None,
        }
    }

    pub(crate) fn deferred_o1_binding_readiness(
        &self,
        output_generation: u64,
    ) -> DeferredO1BindingReadiness {
        // A historical last-presented mismatch is not stale while the exact
        // expected predecessor remains a live physical owner.
        let Some(ready) = self.ready.as_ref() else {
            return DeferredO1BindingReadiness::NotDeferred;
        };
        let FramePresentationReservation::DeferredO1(intent) = ready.reservation else {
            return DeferredO1BindingReadiness::NotDeferred;
        };
        if intent.output_generation != output_generation
            || intent.predecessor.pool_generation != self.pool_generation
            || intent.clock_generation != self.pool_generation
        {
            return DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::GenerationMismatch);
        }
        let live_predecessor = self.deferred_o1_predecessor();
        let Some((predecessor, actual_claim)) = self.last_presented_primary_anchor else {
            return if live_predecessor == Some(intent.predecessor) {
                DeferredO1BindingReadiness::WaitingForPredecessor
            } else {
                DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::IdentityMismatch)
            };
        };
        if intent.clock_generation != actual_claim.clock_generation {
            return DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::GenerationMismatch);
        }
        if intent.predecessor == predecessor {
            DeferredO1BindingReadiness::Bindable {
                predecessor,
                actual_claim,
            }
        } else if live_predecessor == Some(intent.predecessor) {
            DeferredO1BindingReadiness::WaitingForPredecessor
        } else {
            DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::IdentityMismatch)
        }
    }

    pub(crate) fn deferred_o1_binding_candidate(
        &self,
        output_generation: u64,
        bind_at: MonotonicTimestampNs,
    ) -> io::Result<
        Option<(
            OutputTransactionId,
            PresentationTarget,
            KmsSubmitWindow,
            u64,
        )>,
    > {
        let readiness = self.deferred_o1_binding_readiness(output_generation);
        self.deferred_o1_binding_candidate_for_readiness(readiness, bind_at)
    }

    pub(crate) fn deferred_o1_binding_candidate_for_readiness(
        &self,
        readiness: DeferredO1BindingReadiness,
        bind_at: MonotonicTimestampNs,
    ) -> io::Result<
        Option<(
            OutputTransactionId,
            PresentationTarget,
            KmsSubmitWindow,
            u64,
        )>,
    > {
        let (predecessor, actual_claim) = match readiness {
            DeferredO1BindingReadiness::NotDeferred
            | DeferredO1BindingReadiness::WaitingForPredecessor => return Ok(None),
            DeferredO1BindingReadiness::Stale(_) => {
                return Err(io::Error::other(
                    "deferred O1 predecessor identity is stale at binding",
                ));
            }
            DeferredO1BindingReadiness::Bindable {
                predecessor,
                actual_claim,
            } => (predecessor, actual_claim),
        };
        let Some(frame) = self.ready.as_ref() else {
            return Ok(None);
        };
        let FramePresentationReservation::DeferredO1(intent) = frame.reservation else {
            return Ok(None);
        };
        if intent.predecessor != predecessor {
            return Err(io::Error::other(
                "deferred O1 predecessor identity changed before binding",
            ));
        }
        let earliest_submit_ns = bind_at
            .get()
            .max(actual_claim.presentation_time.get().saturating_add(100_000));
        let earliest_submit = MonotonicTimestampNs::new(earliest_submit_ns);
        let mut claim = actual_claim
            .successor(intent.refresh_interval)
            .ok_or_else(|| io::Error::other("deferred O1 successor claim overflowed"))?;
        let original_window = frame.require_fixed_submit_window()?;
        // Keep the common one-refresh path cheap. If the earliest submit
        // already misses that window, jump directly to the first viable
        // physical successor instead of walking every missed refresh.
        if earliest_submit_ns
            > claim
                .presentation_time
                .get()
                .saturating_sub(original_window.apply_guard_ns())
        {
            let refresh_ns = u64::try_from(intent.refresh_interval.as_nanos())
                .ok()
                .filter(|interval| *interval > 0)
                .ok_or_else(|| io::Error::other("invalid deferred O1 refresh interval"))?;
            let minimum_presentation_ns = earliest_submit_ns
                .checked_add(original_window.apply_guard_ns())
                .ok_or_else(|| io::Error::other("deferred O1 feasible claim overflowed"))?;
            let extra_intervals = minimum_presentation_ns
                .saturating_sub(claim.presentation_time.get())
                .div_ceil(refresh_ns);
            let advance_ns = extra_intervals
                .checked_mul(refresh_ns)
                .ok_or_else(|| io::Error::other("deferred O1 feasible claim overflowed"))?;
            claim.sequence = claim
                .sequence
                .checked_add(extra_intervals)
                .ok_or_else(|| io::Error::other("deferred O1 feasible claim overflowed"))?;
            claim.presentation_time = MonotonicTimestampNs::new(
                claim
                    .presentation_time
                    .get()
                    .checked_add(advance_ns)
                    .ok_or_else(|| io::Error::other("deferred O1 feasible claim overflowed"))?,
            );
        }
        let target = intent.bind_target(claim, earliest_submit);
        let window = original_window
            .rebind(target.presentation_time.get(), earliest_submit_ns)
            .map_err(|_| io::Error::other("deferred O1 successor submit window is unreachable"))?;
        let advanced_intervals = claim
            .sequence
            .saturating_sub(actual_claim.sequence)
            .saturating_sub(1);
        Ok(Some((
            frame.transaction_id,
            target,
            window,
            advanced_intervals,
        )))
    }

    pub(crate) fn commit_deferred_o1_binding(
        &mut self,
        transaction_id: OutputTransactionId,
        target: PresentationTarget,
        submit_window: KmsSubmitWindow,
    ) -> io::Result<()> {
        let expected_identity = self
            .ready_identity()
            .ok_or_else(|| io::Error::other("deferred O1 frame is no longer ready"))?;
        let prepared = self.prepare_deferred_o1_binding_commit(
            expected_identity,
            transaction_id,
            target,
            submit_window,
        )?;
        self.commit_prepared_deferred_o1_binding(prepared);
        Ok(())
    }

    /// Commit both physical and protocol ownership only after the exact
    /// completed predecessor and the authoritative clock agree. No KMS work
    /// is submitted here; the ordinary READY path retains that responsibility.
    pub(crate) fn bind_ready_deferred_vrr(
        &mut self,
        ledger: &mut crate::native_output::presentation::ledger::OutputTransactionLedger,
        pacing: &mut crate::native_output::pacing::NativeFramePacing,
        scheduler: &oblivion_one::native::scheduler::NativeFrameScheduler,
        output_generation: u64,
        clock: &oblivion_one::native::presentation_deadline::PresentationDeadlinePlanner,
        now: MonotonicTimestampNs,
        adaptive_sync_still_confirmed: bool,
    ) -> io::Result<bool> {
        let Some(ready) = self.ready.as_ref() else {
            return Ok(false);
        };
        let FramePresentationReservation::DeferredVrr(intent) = ready.reservation else {
            return Ok(false);
        };
        if self.pending.is_some() || self.worker_queued.is_some() {
            return Ok(false);
        }
        let expected = intent.predecessor();
        if !adaptive_sync_still_confirmed
            || expected.output_generation != output_generation
            || self.pool_generation != output_generation
            || expected.output != self.output_id
        {
            return Err(io::Error::other("deferred VRR presentation state changed"));
        }
        let (anchor, claim) = self
            .last_presented_primary_anchor
            .ok_or_else(|| io::Error::other("deferred VRR predecessor completion missing"))?;
        if anchor.transaction_id.get() != expected.transaction.get()
            || anchor.token != expected.token
            || anchor.pool_generation != self.pool_generation
            || claim.opportunity_id() != expected.opportunity
        {
            return Err(io::Error::other(
                "deferred VRR predecessor identity changed",
            ));
        }
        let opportunity = intent
            .bind_after_pageflip(
                expected,
                claim.presentation_time,
                ready.rendered_at,
                now,
                clock,
            )
            .map_err(|error| io::Error::other(format!("deferred VRR bind rejected: {error:?}")))?;
        let reservation = crate::native_output::presentation::transaction::VariablePresentationReservation::try_new(
            opportunity, PresentationTargetReason::ReactiveDouble,
        ).ok_or_else(|| io::Error::other("deferred VRR binding has no variable window"))?.with_overlap_origin();
        self.validate_later_primary_reservation(FramePresentationReservation::Variable(
            reservation,
        ))?;
        let id = ready.transaction_id;
        let record = ledger
            .transaction(id)
            .ok_or_else(|| io::Error::other("deferred VRR ledger owner missing"))?;
        let descriptor = record.descriptor();
        if descriptor.output_id() != ready.output_id
            || descriptor.obligations().frame_batch_id() != Some(ready.protocol_batch_id)
            || descriptor.planes().primary() != (crate::native_output::presentation::transaction::PrimaryPlaneAssignment::CompositorFramebuffer { slot: ready.slot, framebuffer_id: ready.framebuffer_id.get() })
            || descriptor.reservation() != ready.reservation
            || !matches!(descriptor.content(), crate::native_output::presentation::transaction::OutputTransactionContent::Composited {frame_id,render_generation,pool_generation,..}
                if frame_id == ready.id && render_generation == ready.render_generation && pool_generation == ready.pool_generation)
        {
            return Err(io::Error::other("deferred VRR ledger owner mismatch"));
        }
        let before = OutputFrameIdentitySnapshot::from(ready);
        let mut after = before;
        after.reservation = FramePresentationReservation::Variable(reservation);
        if !scheduler.ready_frame_queued() || scheduler.ready_target().is_some() {
            return Err(io::Error::other(
                "deferred VRR scheduler has no untimed READY owner",
            ));
        }
        let prepared = ledger
            .prepare_deferred_vrr_binding(id, intent, reservation)
            .map_err(io::Error::other)?;
        let pacing_binding = pacing
            .prepare_vrr_physical_metadata_rebase(before, after)
            .map_err(io::Error::other)?;
        // Every owner preflighted; no fallible operation after this point.
        ledger.commit_prepared_deferred_o1_binding(prepared);
        pacing.commit_vrr_physical_metadata_rebase(pacing_binding);
        let ready = self
            .ready
            .as_mut()
            .expect("preflighted VRR owner remains READY");
        ready.reservation = FramePresentationReservation::Variable(reservation);
        ready.presentation_timing = KmsPresentationTiming::variable(now.get());
        Ok(true)
    }

    pub(crate) fn prepare_deferred_o1_binding_commit(
        &self,
        expected_identity: OutputFrameIdentitySnapshot,
        transaction_id: OutputTransactionId,
        target: PresentationTarget,
        submit_window: KmsSubmitWindow,
    ) -> io::Result<PreparedDeferredO1SwapchainBinding> {
        let ready_identity = self
            .ready_identity()
            .ok_or_else(|| io::Error::other("deferred O1 frame is no longer ready"))?;
        if ready_identity != expected_identity || ready_identity.transaction_id != transaction_id {
            return Err(io::Error::other(
                "deferred O1 physical identity changed before binding",
            ));
        }
        if !matches!(
            ready_identity.reservation,
            FramePresentationReservation::DeferredO1(_)
        ) {
            return Err(io::Error::other("deferred O1 frame was already bound"));
        }
        self.validate_later_primary_target(target)?;
        Ok(PreparedDeferredO1SwapchainBinding {
            expected_identity,
            transaction_id,
            target,
            submit_window,
        })
    }

    pub(crate) fn commit_prepared_deferred_o1_binding(
        &mut self,
        prepared: PreparedDeferredO1SwapchainBinding,
    ) {
        let ready = self
            .ready
            .as_mut()
            .expect("preflighted deferred O1 frame remains ready");
        debug_assert_eq!(
            OutputFrameIdentitySnapshot::from(&*ready),
            prepared.expected_identity
        );
        debug_assert_eq!(ready.transaction_id, prepared.transaction_id);
        debug_assert!(matches!(
            ready.reservation,
            FramePresentationReservation::DeferredO1(_)
        ));
        ready.reservation = FramePresentationReservation::Fixed(prepared.target);
        ready.presentation_timing = KmsPresentationTiming::Fixed(prepared.submit_window);
    }

    pub(crate) fn record_deferred_o1_binding_timing_evidence(
        &mut self,
        expected_identity: OutputFrameIdentitySnapshot,
        evidence: DeferredO1BindingTimingEvidence,
    ) -> bool {
        let Some(ready) = self.ready.as_mut() else {
            return false;
        };
        if OutputFrameKey::from(&*ready) != OutputFrameKey::from(&expected_identity)
            || !matches!(ready.reservation, FramePresentationReservation::Fixed(_))
            || ready.deferred_o1_binding_timing.is_some()
        {
            return false;
        }
        ready.deferred_o1_binding_timing = Some(evidence);
        true
    }

    pub(crate) fn ready_submit_window(&self) -> Option<KmsSubmitWindow> {
        self.ready
            .as_ref()
            .and_then(RenderedOutputFrame::fixed_submit_window)
    }

    pub(crate) fn pending_frame_mut(&mut self) -> Option<&mut RenderedOutputFrame> {
        self.pending.as_mut().map(|pending| &mut pending.frame)
    }

    pub(crate) fn ready_render_fence_is_signaled(&self) -> io::Result<bool> {
        self.ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?
            .render_fence
            .is_signaled_nonblocking()
    }

    pub(crate) fn ready_render_fence_fd(&self) -> Option<RawFd> {
        self.ready
            .as_ref()?
            .render_fence
            .readiness_fd()
            .map(AsRawFd::as_raw_fd)
    }

    pub(crate) fn duplicate_ready_render_completion_fd(&self) -> io::Result<OwnedFd> {
        self.ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?
            .render_fence
            .duplicate_completion_fd()
    }

    pub(crate) fn pending_timing_fd(&self) -> Option<RawFd> {
        self.pending
            .as_ref()?
            .frame
            .render_fence
            .timing_fd()
            .map(AsRawFd::as_raw_fd)
    }

    pub(crate) fn ready_slot(&self) -> Option<OutputSlotId> {
        self.ready.as_ref().map(|ready| ready.slot)
    }

    pub(crate) fn ready_transaction_id(&self) -> Option<OutputTransactionId> {
        self.ready.as_ref().map(|ready| ready.transaction_id)
    }

    pub(crate) const fn rendering_slot(&self) -> Option<OutputSlotId> {
        self.rendering
    }

    pub(crate) const fn rendering_reservation(&self) -> Option<FramePresentationReservation> {
        self.rendering_reservation
    }

    pub(crate) fn quarantine_slot_id(&self) -> Option<OutputSlotId> {
        self.quarantine.as_ref().map(|quarantine| quarantine.slot)
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        self.quarantine.is_some()
    }

    pub(crate) fn free_slot_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| self.slot_is_free(*slot))
            .count()
    }

    pub(crate) fn validate_invariants(&self) -> io::Result<()> {
        self.validate_invariants_diagnostic()
            .map_err(io::Error::other)
    }

    pub(crate) fn validate_invariants_diagnostic(
        &self,
    ) -> Result<(), OutputSwapchainInvariantError> {
        let roles = [
            (OutputSwapchainRole::Current, Some(self.current)),
            (OutputSwapchainRole::WorkerQueued, self.worker_queued_slot()),
            (OutputSwapchainRole::KernelSubmitted, self.pending_slot()),
            (OutputSwapchainRole::Ready, self.ready_slot()),
            (OutputSwapchainRole::Rendering, self.rendering),
            (OutputSwapchainRole::Quarantined, self.quarantine_slot_id()),
        ];
        let mut owner_count = 0;
        for (index, (role, maybe_slot)) in roles.iter().enumerate() {
            let Some(slot) = maybe_slot else {
                continue;
            };
            owner_count += 1;
            if !self.slots.contains(*slot) {
                return Err(OutputSwapchainInvariantError::SlotOutsidePool {
                    role: *role,
                    slot: *slot,
                });
            }
            for (first_role, first_slot) in &roles[..index] {
                if *first_slot == Some(*slot) {
                    return Err(OutputSwapchainInvariantError::SlotAliasing {
                        slot: *slot,
                        first_role: *first_role,
                        second_role: *role,
                    });
                }
            }
        }
        for (index, maybe_suspended) in self.suspended.iter().enumerate() {
            let Some(suspended) = maybe_suspended else {
                continue;
            };
            owner_count += 1;
            let role = OutputSwapchainRole::Suspended { index };
            if !self.slots.contains(suspended.slot) {
                return Err(OutputSwapchainInvariantError::SlotOutsidePool {
                    role,
                    slot: suspended.slot,
                });
            }
            for (first_role, first_slot) in &roles {
                if *first_slot == Some(suspended.slot) {
                    return Err(OutputSwapchainInvariantError::SlotAliasing {
                        slot: suspended.slot,
                        first_role: *first_role,
                        second_role: role,
                    });
                }
            }
            for (first_index, previous) in self.suspended[..index].iter().enumerate() {
                if previous
                    .as_ref()
                    .is_some_and(|previous| previous.slot == suspended.slot)
                {
                    return Err(OutputSwapchainInvariantError::SlotAliasing {
                        slot: suspended.slot,
                        first_role: OutputSwapchainRole::Suspended { index: first_index },
                        second_role: role,
                    });
                }
            }
        }
        if owner_count > EXPLICIT_OUTPUT_SLOT_CAPACITY {
            return Err(OutputSwapchainInvariantError::OwnershipCapacityExceeded {
                owner_count,
                capacity: EXPLICIT_OUTPUT_SLOT_CAPACITY,
            });
        }
        if let (Some(ready_slot), Some(rendering_slot)) = (self.ready_slot(), self.rendering) {
            return Err(OutputSwapchainInvariantError::MultiplePreparedFrames {
                ready_slot,
                rendering_slot,
            });
        }
        match (self.rendering, self.rendering_reservation) {
            (None, Some(_)) => {
                return Err(OutputSwapchainInvariantError::RenderingReservationWithoutSlot);
            }
            (Some(_), Some(reservation)) => {
                let generation = match reservation {
                    FramePresentationReservation::DeferredVrr(intent) => {
                        Some(intent.predecessor().opportunity.clock_generation())
                    }
                    _ => reservation
                        .physical_opportunity_id()
                        .map(|id| id.clock_generation()),
                };
                if let Some(actual_generation) = generation
                    && actual_generation != self.pool_generation
                {
                    return Err(
                        OutputSwapchainInvariantError::RenderingReservationGenerationMismatch {
                            expected_pool_generation: self.pool_generation,
                            actual_generation,
                        },
                    );
                }
            }
            _ => {}
        }
        if self.pending.is_some()
            && self.worker_queued.is_some()
            && (self.ready.is_some() || self.rendering.is_some())
        {
            return Err(
                OutputSwapchainInvariantError::FuturePrimaryOwnershipExceeded {
                    pending: true,
                    worker_queued: true,
                    prepared: true,
                },
            );
        }
        for (role, frame) in [
            (
                OutputSwapchainRole::KernelSubmitted,
                self.pending.as_ref().map(|pending| &pending.frame),
            ),
            (
                OutputSwapchainRole::WorkerQueued,
                self.worker_queued.as_ref().map(|queued| &queued.frame),
            ),
            (OutputSwapchainRole::Ready, self.ready.as_ref()),
        ] {
            let Some(frame) = frame else {
                continue;
            };
            let identity = OutputFrameIdentitySnapshot::from(frame);
            frame.validate_presentation_domain().map_err(|error| {
                OutputSwapchainInvariantError::FramePresentationDomainInvalid {
                    role,
                    identity,
                    cause: error.to_string(),
                }
            })?;
            if frame.pool_generation != self.pool_generation {
                return Err(OutputSwapchainInvariantError::FramePoolGenerationMismatch {
                    role,
                    identity,
                    expected_pool_generation: self.pool_generation,
                    actual_pool_generation: frame.pool_generation,
                });
            }
            match frame.reservation {
                FramePresentationReservation::Fixed(target) => {
                    self.validate_target_claim(target).map_err(|error| {
                        OutputSwapchainInvariantError::FrameTargetClaimInvalid {
                            role,
                            identity,
                            cause: error.to_string(),
                        }
                    })?;
                    let claim_generation = target.physical_claim().clock_generation;
                    if target.clock_generation != self.pool_generation
                        || claim_generation != self.pool_generation
                    {
                        return Err(
                            OutputSwapchainInvariantError::FrameTargetGenerationMismatch {
                                role,
                                identity,
                                pool_generation: self.pool_generation,
                                target_generation: target.clock_generation,
                                claim_generation,
                            },
                        );
                    }
                }
                FramePresentationReservation::Variable(reservation) => {
                    let actual_generation = reservation.opportunity().id().clock_generation();
                    if actual_generation != self.pool_generation {
                        return Err(
                            OutputSwapchainInvariantError::VariableOpportunityGenerationMismatch {
                                role,
                                identity,
                                expected_pool_generation: self.pool_generation,
                                actual_generation,
                            },
                        );
                    }
                }
                FramePresentationReservation::DeferredO1(_) => {}
                FramePresentationReservation::DeferredVrr(intent) => {
                    let actual_generation = intent.predecessor().opportunity.clock_generation();
                    if actual_generation != self.pool_generation {
                        return Err(
                            OutputSwapchainInvariantError::VariableOpportunityGenerationMismatch {
                                role,
                                identity,
                                expected_pool_generation: self.pool_generation,
                                actual_generation,
                            },
                        );
                    }
                }
            }
        }
        for (index, maybe_suspended) in self.suspended.iter().enumerate() {
            let Some(suspended) = maybe_suspended else {
                continue;
            };
            if suspended.pool_generation != self.pool_generation {
                return Err(
                    OutputSwapchainInvariantError::SuspendedPoolGenerationMismatch {
                        slot: suspended.slot,
                        expected_pool_generation: self.pool_generation,
                        actual_pool_generation: suspended.pool_generation,
                    },
                );
            }
            if let Some(frame) = suspended.abandoned_frame.as_ref()
                && (frame.pool_generation != self.pool_generation || frame.slot != suspended.slot)
            {
                return Err(OutputSwapchainInvariantError::SuspendedFrameOwnerMismatch {
                    slot: suspended.slot,
                    identity: OutputFrameIdentitySnapshot::from(frame),
                    expected_pool_generation: self.pool_generation,
                });
            }
            let _role = OutputSwapchainRole::Suspended { index };
        }
        let claims = [
            self.pending.as_ref().and_then(|pending| {
                pending
                    .frame
                    .reservation
                    .physical_opportunity()
                    .map(|opportunity| opportunity.id())
            }),
            self.worker_queued.as_ref().and_then(|queued| {
                queued
                    .frame
                    .reservation
                    .physical_opportunity()
                    .map(|opportunity| opportunity.id())
            }),
            self.ready.as_ref().and_then(|ready| {
                ready
                    .reservation
                    .physical_opportunity()
                    .map(|opportunity| opportunity.id())
            }),
        ];
        let frontier = PresentationOpportunityFrontier::from_claims(claims.into_iter().flatten())
            .map_err(|error| {
            OutputSwapchainInvariantError::PresentationOpportunityFrontierInvalid {
                cause: format!("{error:?}"),
            }
        })?;
        let _latest_claim = frontier.latest();
        self.validate_live_future_primary_claims_diagnostic()
    }

    /// Pacing mode controls admission; it does not change which existing
    /// swapchain ownership states are structurally valid.
    pub(crate) fn validate_invariants_for(
        &self,
        _pacing_mode: NativeOutputPacingMode,
    ) -> io::Result<()> {
        self.validate_invariants()
    }

    fn quarantine_slot(
        &mut self,
        slot: OutputSlotId,
        timing_fence: Option<OwnedFd>,
        reason: OutputQuarantineReason,
        abandoned_frame: Option<RenderedOutputFrame>,
    ) -> io::Result<()> {
        if self.quarantine.is_some() {
            return Err(io::Error::other("an output slot is already quarantined"));
        }
        if self.suspended_slot_id(slot).is_some() {
            return Err(io::Error::other(
                "output slot is already owned by suspended output",
            ));
        }
        self.quarantine = Some(QuarantinedOutputSlot {
            slot,
            pool_generation: self.pool_generation,
            timing_fence,
            reason,
            abandoned_frame,
        });
        Ok(())
    }

    #[track_caller]
    fn ensure_operational(&self) -> io::Result<()> {
        if self.quarantine.is_some() {
            let caller = std::panic::Location::caller();
            return Err(io::Error::other(format!(
                "explicit output swapchain is quarantined and non-renderable at {}:{}",
                caller.file(),
                caller.line(),
            )));
        }
        if self.has_suspended_ownership() {
            return Err(io::Error::other(
                "explicit output swapchain has suspend-owned slots and is non-renderable",
            ));
        }
        Ok(())
    }

    fn ensure_suspendable(&self) -> io::Result<()> {
        if self.quarantine.is_some() {
            return Err(io::Error::other(
                "fatal output quarantine blocks session suspension recovery",
            ));
        }
        Ok(())
    }

    fn suspend_owned_slot(
        &mut self,
        suspended_index: usize,
        slot: OutputSlotId,
        timing_fence: Option<OwnedFd>,
        frame: RenderedOutputFrame,
    ) {
        assert!(
            self.suspended_slot_id(slot).is_none(),
            "output slot is already owned by suspended output"
        );
        let entry = self
            .suspended
            .get_mut(suspended_index)
            .expect("suspended output ownership index was preflighted");
        assert!(
            entry.is_none(),
            "suspended output ownership slot was preflighted as empty"
        );
        *entry = Some(SuspendedOutputSlot {
            slot,
            pool_generation: self.pool_generation,
            timing_fence,
            abandoned_frame: Some(frame),
        });
    }

    fn empty_suspended_slot_index(&self) -> io::Result<usize> {
        self.suspended
            .iter()
            .position(Option::is_none)
            .ok_or_else(|| {
                io::Error::other("suspended output ownership exceeds explicit pool capacity")
            })
    }

    fn suspended_slot_id(&self, slot: OutputSlotId) -> Option<OutputSlotId> {
        self.suspended
            .iter()
            .flatten()
            .find(|suspended| suspended.slot == slot)
            .map(|suspended| suspended.slot)
    }

    pub(crate) fn has_suspended_ownership(&self) -> bool {
        self.suspended.iter().any(Option::is_some)
    }

    fn suspended_slot_fence_signaled(&self, suspended: &SuspendedOutputSlot) -> io::Result<bool> {
        if suspended.timing_fence.is_none() {
            return suspended
                .abandoned_frame
                .as_ref()
                .map_or(Ok(true), |frame| {
                    frame.render_fence.is_signaled_nonblocking()
                });
        }
        let fence = suspended.timing_fence.as_ref().expect("checked above");
        poll_completion_fd(
            fence.as_raw_fd(),
            "suspended output render fence reported poll failure",
        )
    }

    fn validate_worker_queued_frame(&self, frame: &RenderedOutputFrame) -> io::Result<()> {
        if self.ready.as_ref().is_some_and(|ready| {
            ready.slot != frame.slot
                || ready.id != frame.id
                || ready.transaction_id != frame.transaction_id
                || ready.pool_generation != frame.pool_generation
                || ready.reservation != frame.reservation
        }) {
            return Err(io::Error::other(
                "worker-queued frame does not match ready ownership",
            ));
        }
        if frame.pool_generation != self.pool_generation
            || frame.slot == self.current
            || self.pending_slot() == Some(frame.slot)
            || self.quarantine_slot_id() == Some(frame.slot)
            || self.rendering == Some(frame.slot)
        {
            return Err(io::Error::other(
                "worker-queued frame identity aliases another output owner",
            ));
        }
        self.validate_ready_frame_for_submission(frame)
    }

    fn validate_ready_frame_for_submission(&self, frame: &RenderedOutputFrame) -> io::Result<()> {
        frame.validate_presentation_domain()?;
        if frame.reservation.is_unbound() {
            return Err(io::Error::other(
                "deferred O1 frame cannot be submitted before physical opportunity binding",
            ));
        }
        self.validate_later_primary_reservation(frame.reservation)
    }

    fn validate_later_primary_target(&self, target: PresentationTarget) -> io::Result<()> {
        self.validate_target_claim(target)?;
        self.validate_later_primary_reservation(FramePresentationReservation::Fixed(target))
    }

    fn validate_later_primary_reservation(
        &self,
        reservation: FramePresentationReservation,
    ) -> io::Result<()> {
        if let Some(id) = reservation.physical_opportunity_id()
            && id.clock_generation() != self.pool_generation
        {
            return Err(io::Error::other(
                "output frame belongs to an old presentation generation",
            ));
        }
        if let Some(last_presented) = self.last_presented_primary_claim {
            validate_claim_before_reservation(last_presented, reservation)?;
        }
        if let Some(worker) = &self.worker_queued {
            validate_strictly_later_reservation(worker.frame.reservation, reservation)
        } else if let Some(pending) = &self.pending {
            validate_strictly_later_reservation(pending.frame.reservation, reservation)
        } else {
            Ok(())
        }
    }

    fn validate_live_future_primary_claims_diagnostic(
        &self,
    ) -> Result<(), OutputSwapchainInvariantError> {
        let frames = [
            (
                OutputSwapchainRole::KernelSubmitted,
                self.pending.as_ref().map(|pending| &pending.frame),
            ),
            (
                OutputSwapchainRole::WorkerQueued,
                self.worker_queued.as_ref().map(|queued| &queued.frame),
            ),
            (OutputSwapchainRole::Ready, self.ready.as_ref()),
        ];
        let mut previous: Option<(
            OutputSwapchainRole,
            OutputFrameIdentitySnapshot,
            FramePresentationReservation,
        )> = None;
        for (role, maybe_frame) in frames {
            let Some(frame) = maybe_frame else {
                continue;
            };
            let reservation = frame.reservation;
            if reservation.is_unbound() {
                continue;
            }
            let identity = OutputFrameIdentitySnapshot::from(frame);
            if let Some(last_presented) = self.last_presented_primary_claim {
                validate_claim_before_reservation(last_presented, reservation).map_err(
                    |error| OutputSwapchainInvariantError::FutureClaimOrderInvalid {
                        role,
                        identity,
                        cause: error.to_string(),
                    },
                )?;
            }
            if let Some((_, _, earlier)) = previous {
                validate_strictly_later_reservation(earlier, reservation).map_err(|error| {
                    OutputSwapchainInvariantError::FutureClaimOrderInvalid {
                        role,
                        identity,
                        cause: error.to_string(),
                    }
                })?;
            }
            previous = Some((role, identity, reservation));
        }
        Ok(())
    }

    fn validate_target_claim(&self, target: PresentationTarget) -> io::Result<()> {
        let claim = target.physical_claim();
        if claim.clock_generation != target.clock_generation {
            return Err(io::Error::other(
                "presentation target claim belongs to another clock generation",
            ));
        }
        if target.is_binding()
            && (claim.sequence != target.sequence
                || claim.presentation_time != target.presentation_time)
        {
            return Err(io::Error::other(
                "reserved presentation target claim does not match its target",
            ));
        }
        Ok(())
    }

    fn slot_is_free(&self, slot: OutputSlotId) -> bool {
        slot != self.current
            && self.worker_queued_slot() != Some(slot)
            && self.pending_slot() != Some(slot)
            && self.ready_slot() != Some(slot)
            && self.rendering != Some(slot)
            && self.quarantine_slot_id() != Some(slot)
            && self.suspended_slot_id(slot).is_none()
    }

    pub(crate) fn residency_protection(
        &self,
        slot: OutputSlotId,
    ) -> crate::gpu_residency::OutputSlotProtection {
        if slot == self.current {
            crate::gpu_residency::OutputSlotProtection::ScanoutPinned
        } else if self.slot_is_free(slot) {
            crate::gpu_residency::OutputSlotProtection::FixedPoolReusable
        } else {
            crate::gpu_residency::OutputSlotProtection::SynchronizationPinned
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::presentation::plane::{
        FrozenCursorTestPolicy, FrozenPrimaryCursorPresentation, PresentedCursorDelivery,
    };
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn output_slot_linear_payload_scales_with_resolution_and_capacity() {
        for (width, height, one_slot, two_slots, three_slots) in [
            (1920, 1080, 8_294_400, 16_588_800, 24_883_200),
            (2560, 1440, 14_745_600, 29_491_200, 44_236_800),
            (3840, 2160, 33_177_600, 66_355_200, 99_532_800),
        ] {
            assert_eq!(output_slot_linear_payload_bytes(width, height), one_slot);
            assert_eq!(output_pool_linear_payload_bytes(width, height), three_slots);
            assert_eq!(
                output_pool_linear_payload_bytes(width, height) - one_slot,
                two_slots
            );
            assert_eq!(
                incremental_third_slot_linear_payload_bytes(width, height),
                one_slot
            );
        }
    }

    fn test_render_fence() -> NativeRenderFence {
        let mut pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        unsafe { libc::close(pipe[1]) };
        NativeRenderFence::from_submission_fd(unsafe { OwnedFd::from_raw_fd(pipe[0]) })
    }

    fn fd_is_open(fd: i32) -> bool {
        (unsafe { libc::fcntl(fd, libc::F_GETFD) }) >= 0
    }

    fn explicit_slot_set() -> OutputSlotSet {
        OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("three-slot output pool")
    }

    #[test]
    fn invariant_diagnostics_distinguish_aliases_from_generation_failures() {
        let current = OutputSlotId::new(0).expect("current slot");
        let mut aliased =
            AtomicOutputSwapchain::from_presented_slots(explicit_slot_set(), current, 1)
                .expect("test swapchain");
        aliased.rendering = Some(current);
        assert_eq!(
            aliased.validate_invariants_diagnostic(),
            Err(OutputSwapchainInvariantError::SlotAliasing {
                slot: current,
                first_role: OutputSwapchainRole::Current,
                second_role: OutputSwapchainRole::Rendering,
            }),
            "only the same physical slot held by two roles is classified as aliasing"
        );

        let mut wrong_generation =
            AtomicOutputSwapchain::from_presented_slots(explicit_slot_set(), current, 1)
                .expect("test swapchain");
        let ready_slot = wrong_generation.acquire_render_slot().unwrap();
        let frame = test_frame(
            &wrong_generation,
            ready_slot,
            test_target(1, 1, PresentationTargetReason::Normal),
        );
        wrong_generation.finish_render_owned(frame).unwrap();
        wrong_generation
            .ready
            .as_mut()
            .expect("READY frame")
            .pool_generation = 2;
        assert!(matches!(
            wrong_generation.validate_invariants_diagnostic(),
            Err(OutputSwapchainInvariantError::FramePoolGenerationMismatch {
                role: OutputSwapchainRole::Ready,
                expected_pool_generation: 1,
                actual_pool_generation: 2,
                ..
            })
        ));

        let mut inconsistent =
            AtomicOutputSwapchain::from_presented_slots(explicit_slot_set(), current, 1)
                .expect("test swapchain");
        inconsistent.rendering_reservation = Some(FramePresentationReservation::Fixed(
            test_target(1, 1, PresentationTargetReason::Normal),
        ));
        assert_eq!(
            inconsistent.validate_invariants_diagnostic(),
            Err(OutputSwapchainInvariantError::RenderingReservationWithoutSlot)
        );
    }

    #[test]
    fn physical_frame_key_is_qualified_by_logical_output() {
        let first = OutputFrameKey {
            output_id: OutputId::from_raw(1).expect("nonzero output id"),
            frame_id: 1,
            protocol_batch_id: CompositorFrameBatchId::new(
                NonZeroU64::new(1).expect("nonzero batch id"),
            ),
            transaction_id: OutputTransactionId::new(
                NonZeroU64::new(1).expect("nonzero transaction id"),
            ),
            slot: OutputSlotId::new(0).expect("output slot"),
            framebuffer_id: FramebufferId::new(1).expect("nonzero framebuffer id"),
            render_generation: 1,
            pool_generation: 1,
        };
        let second = OutputFrameKey {
            output_id: OutputId::from_raw(2).expect("nonzero output id"),
            ..first
        };

        assert_ne!(first, second);
    }

    #[test]
    fn swapchain_rejects_a_frame_from_another_logical_output() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let first = OutputId::from_raw(1).expect("nonzero output id");
        let second = OutputId::from_raw(2).expect("nonzero output id");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots_for_output(
            first,
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let slot = swapchain.acquire_render_slot().expect("render slot");
        let mut frame = test_frame(
            &swapchain,
            slot,
            test_target(1, 1, PresentationTargetReason::ReactiveDouble),
        );
        frame.output_id = second;

        assert!(swapchain.finish_render_owned(frame).is_err());
    }

    #[test]
    fn deferred_vrr_binding_preserves_exact_ready_owner_and_blocks_early_kms() {
        exercise_deferred_vrr_binding(false, false);
    }

    #[test]
    fn deferred_vrr_worker_finishes_after_predecessor_and_binds_same_owner() {
        exercise_deferred_vrr_binding(true, true);
    }

    #[test]
    fn deferred_vrr_worker_finishes_before_predecessor_and_waits_unbound() {
        exercise_deferred_vrr_binding(false, true);
    }

    fn exercise_deferred_vrr_binding(predecessor_first: bool, worker: bool) {
        use crate::native_output::presentation::ledger::{
            OutputTransactionLedger, OutputTransactionStateKind,
        };
        use crate::native_output::presentation::transaction::{
            OutputTransaction, VariablePresentationReservation,
        };
        use oblivion_one::native::buffering::PresentationOpportunity;
        use oblivion_one::native::presentation_deadline::PresentationDeadlinePlanner;
        use oblivion_one::native::vrr_window::{
            VrrOverlapAdmission, VrrOverlapIntent, VrrOverlapPredecessor, VrrWindowPlanInput,
            VrrWindowPlanner,
        };
        use std::time::Duration;
        let interval = Duration::from_nanos(6_060_606);
        let mut clock = PresentationDeadlinePlanner::new(interval);
        clock.note_presented(now(1_000_000_000));
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).unwrap(),
            OutputSlotId::new(1).unwrap(),
            OutputSlotId::new(2).unwrap(),
        ])
        .unwrap();
        let mut swap =
            AtomicOutputSwapchain::from_presented_slots(slots, OutputSlotId::new(0).unwrap(), 1)
                .unwrap();
        let opportunity = PresentationOpportunity::new(
            clock.next_variable_opportunity_id().unwrap(),
            VrrWindowPlanner::plan(VrrWindowPlanInput {
                anchor: now(1_000_000_000),
                now: now(1_001_000_000),
                not_before: None,
                shortest_interval: interval,
                longest_interval: None,
            })
            .unwrap(),
        );
        let reservation = FramePresentationReservation::Variable(
            VariablePresentationReservation::try_new(
                opportunity,
                PresentationTargetReason::ReactiveDouble,
            )
            .unwrap(),
        );
        let slot = swap
            .acquire_render_slot_for_reservation(1, reservation)
            .unwrap();
        let mut a = test_frame(
            &swap,
            slot,
            test_target(1, 1, PresentationTargetReason::Normal),
        );
        a.reservation = reservation;
        a.presentation_timing = KmsPresentationTiming::variable(1);
        swap.finish_render_owned(a).unwrap();
        let token = PageFlipToken::new(30).unwrap();
        swap.submit_ready(token, None).unwrap();
        let pending = swap.pending_identity().unwrap();
        let predecessor = VrrOverlapPredecessor {
            output: pending.frame.output_id,
            output_generation: 1,
            transaction: NonZeroU64::new(pending.frame.transaction_id.get()).unwrap(),
            token,
            opportunity: opportunity.id(),
        };
        let admission = VrrOverlapAdmission {
            confirmed_adaptive_sync: true,
            predecessor_is_variable_composited: true,
            worker_transport_healthy: true,
            triple_slots_available: true,
            new_owner_content: true,
            no_prepared_primary: true,
            no_queued_commit: true,
            no_interactive_or_timed_work: true,
            stable_owner_interval: Some(interval),
        };
        let intent =
            VrrOverlapIntent::prepare(predecessor, now(1_003_000_000), interval, None, admission)
                .unwrap();
        let deferred = FramePresentationReservation::DeferredVrr(intent);
        let wrong = VrrOverlapIntent::prepare(
            VrrOverlapPredecessor {
                token: PageFlipToken::new(99).unwrap(),
                ..predecessor
            },
            now(1_003_000_000),
            interval,
            None,
            admission,
        )
        .unwrap();
        assert!(
            swap.acquire_render_slot_for_reservation(
                2,
                FramePresentationReservation::DeferredVrr(wrong)
            )
            .is_err()
        );
        assert!(
            swap.acquire_render_slot_for_reservation(1, deferred)
                .is_err()
        );
        let slot = swap
            .acquire_render_slot_for_reservation(2, deferred)
            .unwrap();
        let mut b = test_frame(
            &swap,
            slot,
            test_target(2, 2, PresentationTargetReason::Normal),
        );
        b.reservation = deferred;
        b.presentation_timing = KmsPresentationTiming::variable(1_004_000_000);
        let mut pacing = crate::native_output::pacing::NativeFramePacing::from_env();
        pacing.enable_for_test();
        pacing.queue_visual(1_003_000_000, b.render_generation);
        pacing
            .note_render_started(NativeOutputPacingMode::ReactiveDouble, false)
            .unwrap();
        if worker {
            pacing.mark_render_worker_dispatched().unwrap();
        }
        let actual = now(1_007_000_000);
        if predecessor_first {
            let physical = clock.prepare_variable_presented(actual).unwrap();
            complete_physical_predecessor(&mut swap, token, physical.claim());
            clock.commit_presented(physical);
            swap.validate_invariants().unwrap();
        }
        let completed_at = if predecessor_first {
            now(1_008_000_000)
        } else {
            now(1_004_000_000)
        };
        b.rendered_at = completed_at;
        swap.finish_render_owned(b).unwrap();
        let before = swap.ready_identity().unwrap();
        let mut ledger = OutputTransactionLedger::new_for_output(before.output_id);
        let transaction = OutputTransaction::composited_deferred_vrr(
            before.output_id,
            before.transaction_id,
            1,
            now(1_003_000_000),
            intent,
            oblivion_one::compositor::DrmContentType::Graphics,
            before.frame_id,
            before.render_generation,
            before.pool_generation,
            before.slot,
            before.framebuffer_id.get(),
            None,
            before.protocol_batch_id,
            None,
        )
        .unwrap();
        ledger.insert(transaction).unwrap();
        assert!(
            ledger
                .mark_ready(before.transaction_id, now(1_004_000_000))
                .is_err()
        );
        assert!(
            ledger
                .mark_queued(before.transaction_id, 1, now(1_004_000_000))
                .is_err()
        );
        assert!(
            ledger
                .mark_submitted(
                    before.transaction_id,
                    PageFlipToken::new(31).unwrap(),
                    now(1_004_000_000)
                )
                .is_err()
        );
        ledger
            .mark_ready_unbound(before.transaction_id, completed_at)
            .unwrap();
        pacing.bind_physical_output_frame(before).unwrap();
        if worker {
            pacing
                .finish_render_worker_with_ready_frame(completed_at.get(), true)
                .unwrap();
        } else {
            pacing.note_ready_frame(completed_at.get(), true);
        }
        let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(165, 0);
        if worker {
            scheduler.note_untimed_ready_frame();
        } else {
            scheduler.note_ready_frame(None);
        }
        assert!(
            swap.take_ready_for_worker(PageFlipToken::new(31).unwrap(), now(1_004_000_000))
                .is_err()
        );
        if !predecessor_first {
            assert!(
                !swap
                    .bind_ready_deferred_vrr(
                        &mut ledger,
                        &mut pacing,
                        &scheduler,
                        1,
                        &clock,
                        completed_at,
                        true,
                    )
                    .unwrap()
            );
            let physical = clock.prepare_variable_presented(actual).unwrap();
            complete_physical_predecessor(&mut swap, token, physical.claim());
            clock.commit_presented(physical);
        }
        let binding_at = actual.max(completed_at);
        // An intervening cursor/physical opportunity cannot be silently
        // turned into a different successor, even for a late worker result.
        let mut overtaken_clock = clock;
        let later = now(1_014_000_000);
        let intervening = overtaken_clock.prepare_variable_presented(later).unwrap();
        overtaken_clock.commit_presented(intervening);
        assert!(
            swap.bind_ready_deferred_vrr(
                &mut ledger,
                &mut pacing,
                &scheduler,
                1,
                &overtaken_clock,
                later,
                true,
            )
            .is_err()
        );
        assert_eq!(swap.ready_identity(), Some(before));
        assert!(pacing.validate_physical_ready_owner(before));
        assert!(
            swap.bind_ready_deferred_vrr(
                &mut ledger,
                &mut pacing,
                &scheduler,
                1,
                &clock,
                binding_at,
                false
            )
            .is_err()
        );
        assert_eq!(swap.ready_identity(), Some(before));
        let scheduler_without_ready =
            oblivion_one::native::scheduler::NativeFrameScheduler::new(165, 0);
        assert!(
            swap.bind_ready_deferred_vrr(
                &mut ledger,
                &mut pacing,
                &scheduler_without_ready,
                1,
                &clock,
                binding_at,
                true
            )
            .is_err()
        );
        assert_eq!(swap.ready_identity(), Some(before));
        assert!(pacing.validate_physical_ready_owner(before));
        assert_eq!(
            ledger
                .transaction(before.transaction_id)
                .unwrap()
                .state()
                .kind(),
            OutputTransactionStateKind::ReadyUnbound
        );
        assert!(
            swap.bind_ready_deferred_vrr(
                &mut ledger,
                &mut pacing,
                &scheduler,
                1,
                &clock,
                binding_at,
                true
            )
            .unwrap()
        );
        let after = swap.ready_identity().unwrap();
        assert!(pacing.validate_physical_ready_owner(after));
        assert!(!pacing.validate_physical_ready_owner(before));
        assert_eq!(pacing.predictive_o1_active_entries_for_test(), 0);
        assert!(
            after
                .reservation
                .variable()
                .unwrap()
                .prepared_with_overlap()
        );
        assert_eq!(after.transaction_id, before.transaction_id);
        assert_eq!(after.slot, before.slot);
        assert_eq!(after.protocol_batch_id, before.protocol_batch_id);
        assert_eq!(
            after.reservation.physical_opportunity_id(),
            clock.next_variable_opportunity_id()
        );
        assert_eq!(
            ledger
                .transaction(after.transaction_id)
                .unwrap()
                .descriptor()
                .reservation(),
            after.reservation
        );
        assert_eq!(
            ledger
                .transaction(after.transaction_id)
                .unwrap()
                .state()
                .kind(),
            OutputTransactionStateKind::Ready
        );
        assert_eq!(swap.ready_submit_window(), None);
        swap.validate_invariants().unwrap();
        assert!(
            swap.take_ready_for_worker(PageFlipToken::new(31).unwrap(), binding_at)
                .is_ok()
        );
    }

    #[test]
    fn worker_transport_preserves_variable_ownership_without_fixed_metadata() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let fixed_target = test_target(2, 2, PresentationTargetReason::Normal);
        let opportunity = oblivion_one::native::buffering::PresentationOpportunity::new(
            fixed_target.physical_opportunity().id(),
            oblivion_one::native::presentation_timing::PresentationTiming::VrrWindow {
                anchor: MonotonicTimestampNs::new(1),
                earliest_present: MonotonicTimestampNs::new(2),
                presentation_not_before: None,
                preferred_present: MonotonicTimestampNs::new(3),
                service_deadline: None,
                shortest_interval: std::time::Duration::from_millis(6),
                longest_interval: Some(std::time::Duration::from_millis(20)),
            },
        );
        let variable_reservation =
            crate::native_output::presentation::transaction::VariablePresentationReservation::try_new(
                opportunity,
                PresentationTargetReason::ReactiveDouble,
            )
            .expect("VRR opportunity creates variable reservation");
        let reservation = FramePresentationReservation::Variable(variable_reservation);
        let slot = swapchain
            .acquire_render_slot_for_reservation(1, reservation)
            .expect("render slot owns its Variable reservation");
        assert_eq!(swapchain.rendering_reservation(), Some(reservation));
        swapchain
            .validate_invariants()
            .expect("Variable rendering owner preserves swapchain invariants");
        let mut frame = test_frame(&swapchain, slot, fixed_target);
        frame.reservation = reservation;
        frame.presentation_timing = KmsPresentationTiming::variable(2);

        let timing = frame.presentation_timing;
        swapchain
            .finish_render_owned(frame)
            .expect("matching Variable reservation and KMS timing become ready");
        assert_eq!(swapchain.ready_identity().unwrap().reservation, reservation);
        assert_eq!(swapchain.ready_presentation_timing(), Some(timing));
        assert_eq!(swapchain.ready_submit_window(), None);

        let token = PageFlipToken::new(77).expect("worker token");
        let _input_fence = swapchain
            .take_ready_for_worker(token, MonotonicTimestampNs::new(4))
            .expect("ready Variable frame enters worker queue");
        let queued = swapchain.worker_queued_identity().expect("queued identity");
        assert_eq!(queued.frame.reservation, reservation);
        assert_eq!(swapchain.latest_future_fixed_target().unwrap(), None);
        swapchain
            .promote_worker_queued(
                token,
                None,
                MonotonicTimestampNs::new(5),
                MonotonicTimestampNs::new(6),
            )
            .expect("worker submission promotes exact Variable owner to pending");
        assert_eq!(
            swapchain.pending_identity().unwrap().frame.reservation,
            reservation
        );
        let completed = swapchain
            .complete_pageflip(token, 1)
            .expect("matching Variable pageflip completes");
        assert_eq!(completed.frame.reservation, reservation);
        assert_eq!(completed.frame.presentation_timing, timing);
        assert_eq!(
            completed.worker_queued_at,
            Some(MonotonicTimestampNs::new(4))
        );
    }

    #[test]
    fn synchronous_transport_preserves_variable_ownership_without_fixed_deadlines() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let slot = swapchain.acquire_render_slot().expect("render slot");
        let target = test_target(2, 2, PresentationTargetReason::ReactiveDouble);
        let mut frame = test_frame(&swapchain, slot, target);
        let opportunity = oblivion_one::native::buffering::PresentationOpportunity::new(
            target.physical_opportunity().id(),
            oblivion_one::native::presentation_timing::PresentationTiming::VrrWindow {
                anchor: MonotonicTimestampNs::new(1),
                earliest_present: MonotonicTimestampNs::new(2),
                presentation_not_before: None,
                preferred_present: MonotonicTimestampNs::new(3),
                service_deadline: None,
                shortest_interval: std::time::Duration::from_millis(6),
                longest_interval: None,
            },
        );
        frame.reservation = FramePresentationReservation::Variable(
            crate::native_output::presentation::transaction::VariablePresentationReservation::try_new(
                opportunity,
                PresentationTargetReason::ReactiveDouble,
            )
            .expect("VRR opportunity creates variable reservation"),
        );
        frame.presentation_timing = KmsPresentationTiming::variable(2);
        let reservation = frame.reservation;

        swapchain
            .finish_render_owned(frame)
            .expect("matching Variable reservation and KMS timing become ready");
        let ready = swapchain.take_ready_for_submission().expect("ready frame");
        swapchain
            .submission_succeeded(
                ready,
                PageFlipToken::new(78).expect("pageflip token"),
                None,
                MonotonicTimestampNs::new(4),
                MonotonicTimestampNs::new(5),
            )
            .expect("sync submit accepts Variable timing without a fixed window");
        let completed = swapchain
            .complete_pageflip(PageFlipToken::new(78).unwrap(), 1)
            .expect("matching synchronous Variable pageflip completes");
        assert_eq!(completed.frame.reservation, reservation);
        assert_eq!(
            completed.frame.presentation_timing,
            KmsPresentationTiming::variable(2)
        );
        assert_eq!(completed.worker_queued_at, None);
    }

    #[test]
    fn suspend_worker_completion_proof_stays_owned_on_token_error() {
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
        let slot = swapchain.acquire_render_slot().unwrap();
        swapchain
            .finish_render(slot, 1, test_render_fence())
            .unwrap();
        let token = PageFlipToken::new(2).unwrap();
        let (completion_fence, _) = swapchain
            .take_ready_for_worker(token, MonotonicTimestampNs::new(1))
            .unwrap();
        let raw_fd = completion_fence.as_raw_fd();
        let mut completion_fence = Some(completion_fence);

        assert!(
            swapchain
                .suspend_abandon_worker_queued_with_completion_fence(
                    PageFlipToken::new(3).unwrap(),
                    &mut completion_fence,
                )
                .is_err()
        );
        assert!(fd_is_open(raw_fd));
    }

    #[test]
    fn returned_worker_input_fence_stays_owned_on_token_error() {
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
        let slot = swapchain.acquire_render_slot().unwrap();
        swapchain
            .finish_render(slot, 1, test_render_fence())
            .unwrap();
        let token = PageFlipToken::new(4).unwrap();
        let (submission_fence, _) = swapchain
            .take_ready_for_worker(token, MonotonicTimestampNs::new(1))
            .unwrap();
        let raw_fd = submission_fence.as_raw_fd();
        let mut submission_fence = Some(submission_fence);

        assert!(
            swapchain
                .restore_worker_queued_submission_fence(
                    PageFlipToken::new(5).unwrap(),
                    &mut submission_fence,
                )
                .is_err()
        );
        assert!(fd_is_open(raw_fd));
    }

    #[test]
    fn returned_worker_input_fence_stays_owned_when_queue_is_missing() {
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
        let mut fence = test_render_fence();
        let submission_fence = fence.take_submission_fd().unwrap();
        let raw_fd = submission_fence.as_raw_fd();
        let mut submission_fence = Some(submission_fence);

        assert!(
            swapchain
                .restore_worker_queued_submission_fence(
                    PageFlipToken::new(6).unwrap(),
                    &mut submission_fence,
                )
                .is_err()
        );
        assert!(submission_fence.is_some());
        assert!(fd_is_open(raw_fd));
    }

    #[test]
    fn suspend_worker_completion_proof_stays_owned_when_fatal_quarantine_blocks_suspend() {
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
        let rendering_slot = swapchain.acquire_render_slot().unwrap();
        swapchain
            .quarantine_rendering(None, OutputQuarantineReason::AtomicSubmitFailure)
            .unwrap();
        assert_eq!(swapchain.quarantine_slot_id(), Some(rendering_slot));

        let mut fence = test_render_fence();
        let submission_fence = fence.take_submission_fd().unwrap();
        let raw_fd = submission_fence.as_raw_fd();
        let mut completion_fence = Some(submission_fence);
        assert!(
            swapchain
                .suspend_abandon_worker_queued_with_completion_fence(
                    PageFlipToken::new(7).unwrap(),
                    &mut completion_fence,
                )
                .is_err()
        );
        assert!(completion_fence.is_some());
        assert!(fd_is_open(raw_fd));
    }

    #[test]
    fn render_fence_timing_evidence_survives_timing_fd_take() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let slot = OutputSlotId::new(1).expect("test slot");
        let target = test_target(1, 10, PresentationTargetReason::ForcedValidation);
        let mut frame = test_frame(&swapchain, slot, target);

        let first = frame
            .sample_fence_timing(MonotonicTimestampNs::new(20))
            .expect("sample timing")
            .expect("closed test pipe is observable");
        frame.mark_fence_timing_accounted();
        assert!(frame.render_fence.take_timing_fd().is_some());

        let second = frame
            .sample_fence_timing(MonotonicTimestampNs::new(30))
            .expect("reuse timing evidence")
            .expect("retained timing evidence");
        assert_eq!(second.signaled_at, first.signaled_at);
        assert_eq!(second.quality, first.quality);
        assert!(second.render_sample_recorded);
    }

    #[test]
    fn worker_suspend_retains_returned_submission_fence_when_timing_duplication_failed() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let slot = swapchain.acquire_render_slot().expect("render slot");
        let mut pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let mut frame = test_frame(
            &swapchain,
            slot,
            test_target(1, 10, PresentationTargetReason::ReactiveDouble),
        );
        frame.render_fence =
            NativeRenderFence::from_submission_fd(unsafe { OwnedFd::from_raw_fd(pipe[0]) });
        let writer = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
        let _ = frame.render_fence.take_timing_fd();
        assert!(frame.render_fence.timing_fd().is_none());
        swapchain
            .finish_render_owned(frame)
            .expect("frame becomes ready");

        let token = PageFlipToken::new(100).expect("worker token");
        let submission_fence = swapchain
            .take_ready_for_worker(token, now(1))
            .expect("frame enters worker queue")
            .0;
        let mut submission_fence = Some(submission_fence);
        swapchain
            .suspend_abandon_worker_queued_with_completion_fence(token, &mut submission_fence)
            .expect("worker frame is retained for suspend");
        assert!(submission_fence.is_none());

        assert!(
            !swapchain
                .suspended_fences_signaled()
                .expect("returned submission fence is the completion proof")
        );
        assert!(swapchain.acquire_render_slot().is_err());
        assert!(swapchain.suspended_fence_fd().unwrap().is_some());
        drop(writer);
        assert!(swapchain.suspended_fences_signaled().unwrap());
        assert!(swapchain.take_suspended_frame().is_some());
        swapchain
            .recover_suspended_slot(true)
            .expect("suspended frame is now safe to retire");
        assert!(swapchain.acquire_render_slot().is_ok());
    }

    #[test]
    fn pending_frame_without_render_or_kms_completion_proof_is_not_releasable() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let slot = swapchain.acquire_render_slot().expect("render slot");
        let mut frame = test_frame(
            &swapchain,
            slot,
            test_target(1, 10, PresentationTargetReason::ReactiveDouble),
        );
        let _ = frame.render_fence.take_timing_fd();
        let _ = frame
            .render_fence
            .take_submission_fd()
            .expect("test submission fence");
        let token = PageFlipToken::new(101).expect("pageflip token");
        swapchain
            .submission_succeeded(frame, token, None, now(1), now(2))
            .expect("frame enters pending ownership");

        assert!(swapchain.pending_fence_signaled().is_err());
        assert_eq!(swapchain.pending_slot(), Some(slot));
    }

    #[test]
    fn pending_kms_out_fence_proves_render_ownership_when_timing_fd_is_missing() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let slot = swapchain.acquire_render_slot().expect("render slot");
        let mut frame = test_frame(
            &swapchain,
            slot,
            test_target(1, 10, PresentationTargetReason::ReactiveDouble),
        );
        let _ = frame.render_fence.take_timing_fd();
        let _ = frame
            .render_fence
            .take_submission_fd()
            .expect("test submission fence");
        let mut out_pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(out_pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let out_writer = unsafe { OwnedFd::from_raw_fd(out_pipe[1]) };
        swapchain
            .submission_succeeded(
                frame,
                PageFlipToken::new(102).expect("pageflip token"),
                Some(unsafe { OwnedFd::from_raw_fd(out_pipe[0]) }),
                now(1),
                now(2),
            )
            .expect("frame enters pending ownership");

        assert!(
            !swapchain
                .pending_fence_signaled()
                .expect("out-fence is a valid completion proof")
        );
        assert!(swapchain.pending_fence_fd().unwrap().is_some());
        drop(out_writer);
        assert!(swapchain.pending_fence_signaled().unwrap());
        assert!(swapchain.retire_pending_after_recovery().is_some());
    }

    #[test]
    fn sustained_predictive_worker_move_recycles_primary_and_cursor_owners() {
        fn render_move_frame(
            swapchain: &mut AtomicOutputSwapchain,
            cursor: &mut crate::native_output::output::NativeAtomicCursor,
            frame_number: u64,
        ) {
            let slot = swapchain
                .acquire_render_slot_for_limit(2)
                .expect("predictive triple buffering must admit one future frame");
            let target = predictive_test_target(frame_number, frame_number.saturating_mul(10));
            let mut frame = test_frame(swapchain, slot, target);
            frame.render_generation = frame_number;
            cursor.set_position(
                i32::try_from(frame_number).expect("test pointer position fits"),
                40,
            );
            let mut cursor_state = cursor.desired().clone();
            cursor_state.visible = true;
            cursor_state.framebuffer_id = Some(91);
            frame.frozen_cursor_plan = FrozenPrimaryCursorPlan {
                delivery: PresentedCursorDelivery::Hardware,
                primary_presentation: FrozenPrimaryCursorPresentation::Preserve,
                cursor_test_policy: FrozenCursorTestPolicy::Skip,
            };
            frame.frozen_cursor_plane_owner = Some(FrozenCursorPlaneOwner {
                revision: cursor.desired_revision(),
                client_source_key: None,
                capability_key: None,
                pin: Some(
                    cursor
                        .pin_framebuffer_for(&cursor_state)
                        .expect("cursor framebuffer must remain owned while rendering"),
                ),
            });
            swapchain
                .finish_render_owned(frame)
                .expect("rendered move frame becomes ready");
        }

        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let mut cursor = crate::native_output::output::test_cursor_for_worker();
        let iterations = 512_u64;
        let mut latest_presented_geometry = 0;

        for frame_number in 1..=iterations {
            if frame_number == 1 {
                render_move_frame(&mut swapchain, &mut cursor, frame_number);
            }

            let token =
                PageFlipToken::new(frame_number.saturating_add(10_000)).expect("worker token");
            let (submission_fence, cursor_owner) = swapchain
                .take_ready_for_worker(token, now(frame_number.saturating_mul(10)))
                .expect("ready primary enters worker queue");
            drop(submission_fence);
            let cursor_owner = cursor_owner.expect("primary carries frozen cursor owner");
            assert_eq!(
                cursor_owner.pin.as_ref().map(|pin| pin.framebuffer_id()),
                Some(FramebufferId::new(91).unwrap())
            );

            if frame_number < iterations {
                render_move_frame(&mut swapchain, &mut cursor, frame_number + 1);
            }
            swapchain
                .validate_invariants_for(NativeOutputPacingMode::PredictiveTriple)
                .expect("worker queued primary plus one ready future remains bounded");

            swapchain
                .promote_worker_queued(
                    token,
                    None,
                    now(frame_number.saturating_mul(10).saturating_add(1)),
                    now(frame_number.saturating_mul(10).saturating_add(2)),
                )
                .expect("worker submission promotes exact primary");
            let completed = swapchain
                .complete_pageflip(token, 1)
                .expect("exact primary pageflip completes");
            assert_eq!(completed.frame.render_generation, frame_number);
            latest_presented_geometry = completed.frame.render_generation;
            swapchain
                .note_physical_primary_presentation(
                    completed
                        .frame
                        .require_fixed_target()
                        .expect("bound target")
                        .physical_claim(),
                )
                .expect("physical primary claim remains ordered");
            drop(cursor_owner);
            swapchain
                .validate_invariants_for(NativeOutputPacingMode::PredictiveTriple)
                .expect("completed primary releases its slot exactly once");
        }

        assert_eq!(latest_presented_geometry, iterations);
        assert_eq!(swapchain.worker_queued_token(), None);
        assert_eq!(swapchain.pending_token(), None);
        assert_eq!(swapchain.ready_identity(), None);
        assert_eq!(swapchain.free_slot_count(), 2);
        assert!(swapchain.acquire_render_slot_for_limit(2).is_ok());
    }

    #[test]
    fn ready_target_replacement_updates_target_and_submit_window_together() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let frontier = test_target(1, 10, PresentationTargetReason::ReactiveDouble);
        swapchain
            .note_physical_primary_presentation(frontier.physical_claim())
            .expect("frontier is the first physical presentation");
        let slot = swapchain.acquire_render_slot().expect("render slot");
        let old_target = test_target(3, 30, PresentationTargetReason::Normal);
        let frame = test_frame(&swapchain, slot, old_target);
        let transaction_id = frame.transaction_id;
        swapchain
            .finish_render_owned(frame)
            .expect("frame becomes ready");

        let mut new_target = test_target(2, 20, PresentationTargetReason::Normal);
        new_target.submit_not_before = MonotonicTimestampNs::new(15);
        new_target.render_start_deadline = new_target.submit_not_before;
        let submit_window = KmsSubmitWindow::try_new(20, 15, 1, 1)
            .expect("replacement target has a reachable KMS window");
        swapchain
            .replace_ready_target(transaction_id, old_target, new_target, submit_window)
            .expect("ready target replacement succeeds");

        let identity = swapchain.ready_identity().expect("ready identity");
        assert_eq!(identity.fixed_target(), Some(new_target));
        let window = swapchain.ready_submit_window().expect("ready window");
        assert_eq!(window.target_presentation_ns(), 20);
        assert_eq!(window.earliest_submit_ns(), 15);
        assert!(
            swapchain
                .validate_ready_target_replacement(transaction_id, old_target, new_target)
                .is_err()
        );
    }

    #[test]
    fn ready_target_replacement_orders_after_a_worker_queued_predecessor() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let frontier = test_target(1, 10, PresentationTargetReason::ReactiveDouble);
        swapchain
            .note_physical_primary_presentation(frontier.physical_claim())
            .expect("frontier is the first physical presentation");

        let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
        swapchain
            .finish_render_owned(test_frame(
                &swapchain,
                predecessor_slot,
                test_target(2, 20, PresentationTargetReason::Normal),
            ))
            .expect("predecessor becomes ready");
        let (submission_fence, _) = swapchain
            .take_ready_for_worker(PageFlipToken::new(21).expect("worker token"), now(21))
            .expect("predecessor enters the worker queue");
        drop(submission_fence);

        let ready_slot = swapchain.acquire_render_slot().expect("ready slot");
        let old_target = test_target(4, 40, PresentationTargetReason::Normal);
        let frame = test_frame(&swapchain, ready_slot, old_target);
        let transaction_id = frame.transaction_id;
        swapchain
            .finish_render_owned(frame)
            .expect("later frame becomes ready");
        let mut new_target = test_target(3, 30, PresentationTargetReason::Normal);
        new_target.submit_not_before = MonotonicTimestampNs::new(25);
        new_target.render_start_deadline = new_target.submit_not_before;
        let submit_window = KmsSubmitWindow::try_new(30, 25, 1, 1)
            .expect("replacement target has a reachable KMS window");

        swapchain
            .replace_ready_target(transaction_id, old_target, new_target, submit_window)
            .expect("replacement remains ordered after the worker predecessor");
        assert_eq!(
            swapchain
                .ready_identity()
                .and_then(|identity| identity.fixed_target()),
            Some(new_target)
        );
    }

    fn test_target(
        sequence: u64,
        presentation_time: u64,
        reason: PresentationTargetReason,
    ) -> PresentationTarget {
        let presentation_time = MonotonicTimestampNs::new(presentation_time);
        PresentationTarget {
            sequence,
            presentation_time,
            submit_not_before: presentation_time,
            render_start_deadline: presentation_time,
            refresh_interval: std::time::Duration::from_nanos(10),
            reason,
            clock_generation: 1,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                sequence,
                presentation_time,
                clock_generation: 1,
            },
            selection_evidence: Default::default(),
        }
    }

    #[test]
    fn admission_count_matches_double_and_triple_across_primary_ownership() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).unwrap(),
            OutputSlotId::new(1).unwrap(),
            OutputSlotId::new(2).unwrap(),
        ])
        .unwrap();
        let mut swapchain =
            AtomicOutputSwapchain::from_presented_slots(slots, OutputSlotId::new(0).unwrap(), 1)
                .unwrap();
        let check = |swapchain: &AtomicOutputSwapchain, double, triple| {
            for (limit, count) in [(1, double), (2, triple)] {
                assert_eq!(swapchain.admissible_free_slot_count(limit), count);
                assert_eq!(
                    swapchain.render_target_available_for_limit(limit),
                    count > 0
                );
            }
        };
        check(&swapchain, 2, 2);
        let slot = swapchain.acquire_render_slot_for_limit(1).unwrap();
        check(&swapchain, 0, 0);
        let frame = test_frame(
            &swapchain,
            slot,
            test_target(1, 10, PresentationTargetReason::ReactiveDouble),
        );
        swapchain.finish_render_owned(frame).unwrap();
        check(&swapchain, 0, 0);
        let token = PageFlipToken::new(41).unwrap();
        let (fence, _) = swapchain
            .take_ready_for_worker(token, MonotonicTimestampNs::new(2))
            .unwrap();
        drop(fence);
        check(&swapchain, 0, 1);
        swapchain
            .promote_worker_queued(
                token,
                None,
                MonotonicTimestampNs::new(3),
                MonotonicTimestampNs::new(4),
            )
            .unwrap();
        check(&swapchain, 0, 1);
        swapchain.complete_pageflip(token, 1).unwrap();
        check(&swapchain, 2, 2);
    }

    fn test_frame(
        swapchain: &AtomicOutputSwapchain,
        slot: OutputSlotId,
        target: PresentationTarget,
    ) -> RenderedOutputFrame {
        let frame_id = swapchain.next_frame_id();
        let now = MonotonicTimestampNs::new(frame_id);
        static NEXT_BATCH: AtomicU64 = AtomicU64::new(1);
        let batch_id = CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(NEXT_BATCH.fetch_add(1, Ordering::Relaxed))
                .expect("test batch ID is nonzero"),
        );
        RenderedOutputFrame {
            output_id: swapchain.output_id,
            id: frame_id,
            transaction_id: OutputTransactionId::new(
                std::num::NonZeroU64::new(frame_id).expect("test transaction ID is nonzero"),
            ),
            slot,
            framebuffer_id: FramebufferId::new(
                frame_id.try_into().expect("test framebuffer ID fits"),
            )
            .expect("test framebuffer ID is nonzero"),
            render_generation: 1,
            pool_generation: 1,
            reservation: FramePresentationReservation::Fixed(target),
            presentation_timing: KmsPresentationTiming::Fixed(
                KmsSubmitWindow::try_new(
                    target.presentation_time.get(),
                    target.submit_not_before().get(),
                    0,
                    0,
                )
                .expect("test submit window"),
            ),
            render_fence: test_render_fence(),
            fence_timing_evidence: None,
            scene_commit: EglSceneFrameCommit::empty_for_test(),
            surface_damage: SurfaceDamagePresentation::default(),
            protocol_batch_id: batch_id,
            composite_started_at: now,
            rendered_at: now,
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
        }
    }

    fn predictive_test_target(sequence: u64, presentation_time: u64) -> PresentationTarget {
        let mut target = test_target(
            sequence,
            presentation_time,
            PresentationTargetReason::PredictedPressure,
        );
        target.refresh_interval = std::time::Duration::from_nanos(6_060_606);
        target.submit_not_before =
            MonotonicTimestampNs::new(presentation_time.saturating_sub(500_000));
        target.render_start_deadline = target.submit_not_before;
        target
    }

    fn test_deferred_frame(
        swapchain: &AtomicOutputSwapchain,
        slot: OutputSlotId,
        predicted_target: PresentationTarget,
        predecessor: O1PredecessorAnchor,
    ) -> RenderedOutputFrame {
        let intent = O1PrepareIntent::from_target(
            predicted_target,
            swapchain.pool_generation(),
            predecessor,
        );
        let mut frame = test_frame(swapchain, slot, predicted_target);
        frame.reservation = FramePresentationReservation::DeferredO1(intent);
        frame
    }

    fn complete_physical_predecessor(
        swapchain: &mut AtomicOutputSwapchain,
        token: PageFlipToken,
        claim: PrimaryRefreshClaim,
    ) {
        swapchain
            .complete_pageflip(token, 1)
            .expect("predecessor pageflip");
        swapchain
            .note_physical_primary_presentation(claim)
            .expect("predecessor physical claim");
    }

    #[test]
    fn advisory_predecessor_claim_allows_reserved_o1_successor_at_swapchain_boundary() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");

        let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
        let mut predecessor = test_target(4, 40, PresentationTargetReason::ReactiveDouble);
        predecessor.physical_claim = PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(20),
            clock_generation: 1,
        };
        swapchain
            .finish_render_owned(test_frame(&swapchain, predecessor_slot, predecessor))
            .expect("predecessor becomes ready");
        swapchain
            .submit_ready(PageFlipToken::new(10).expect("predecessor token"), None)
            .expect("predecessor submits");

        let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
        let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
        successor.physical_claim = PrimaryRefreshClaim {
            sequence: 3,
            presentation_time: MonotonicTimestampNs::new(30),
            clock_generation: 1,
        };

        swapchain
            .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
            .expect("advisory metadata must not reject physical claim order");
        swapchain
            .validate_invariants()
            .expect("claim-ordered predecessor and successor");
    }

    #[test]
    fn deferred_o1_binds_to_first_successor_after_one_interval_miss() {
        let predecessor_claim = PrimaryRefreshClaim {
            sequence: 1,
            presentation_time: MonotonicTimestampNs::new(6_060_606),
            clock_generation: 1,
        };
        let mut predecessor_target = predictive_test_target(1, 6_060_606);
        predecessor_target.physical_claim = predecessor_claim;
        let (mut swapchain, predecessor_token) =
            swapchain_with_submitted_target(predecessor_target);
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("pending predecessor anchor");
        let slot = swapchain
            .acquire_render_slot()
            .expect("deferred render slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                slot,
                predictive_test_target(2, 12_121_212),
                predecessor,
            ))
            .expect("deferred frame becomes ready");
        assert!(swapchain.ready_is_deferred_o1());

        complete_physical_predecessor(
            &mut swapchain,
            predecessor_token,
            PrimaryRefreshClaim {
                sequence: 2,
                presentation_time: MonotonicTimestampNs::new(12_121_212),
                clock_generation: 1,
            },
        );
        let (transaction_id, target, submit_window, advanced_intervals) = swapchain
            .deferred_o1_binding_candidate(1, now(12_200_000))
            .expect("binding candidate lookup")
            .expect("deferred frame should bind");
        assert_eq!(target.physical_claim().sequence, 3);
        assert_eq!(advanced_intervals, 0);
        swapchain
            .commit_deferred_o1_binding(transaction_id, target, submit_window)
            .expect("deferred frame binds once");
        assert!(!swapchain.ready_is_deferred_o1());
        assert_eq!(
            swapchain.ready_identity().unwrap().fixed_target(),
            Some(target)
        );
        assert!(
            swapchain
                .commit_deferred_o1_binding(transaction_id, target, submit_window)
                .is_err()
        );
    }

    #[test]
    fn deferred_o1_target_mutation_preserves_physical_frame_key() {
        let predecessor_target = predictive_test_target(1, 6_060_606);
        let (mut swapchain, predecessor_token) =
            swapchain_with_submitted_target(predecessor_target);
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("pending predecessor anchor");
        let slot = swapchain
            .acquire_render_slot()
            .expect("deferred render slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                slot,
                predictive_test_target(2, 12_121_212),
                predecessor,
            ))
            .expect("deferred frame becomes ready");

        let before_state = swapchain.ready_identity().expect("deferred ready state");
        let before_key = OutputFrameKey::from(&before_state);
        complete_physical_predecessor(
            &mut swapchain,
            predecessor_token,
            PrimaryRefreshClaim {
                sequence: 2,
                presentation_time: MonotonicTimestampNs::new(12_121_212),
                clock_generation: 1,
            },
        );
        let (transaction_id, target, submit_window, _) = swapchain
            .deferred_o1_binding_candidate(1, now(12_200_000))
            .expect("binding candidate lookup")
            .expect("deferred frame should bind");
        swapchain
            .commit_deferred_o1_binding(transaction_id, target, submit_window)
            .expect("deferred frame binds");

        let after_state = swapchain.ready_identity().expect("bound ready state");
        assert_ne!(before_state, after_state);
        assert_eq!(before_key, OutputFrameKey::from(&after_state));
        assert_eq!(
            before_key,
            OutputFrameKey::from(swapchain.ready.as_ref().expect("bound ready frame"))
        );
    }

    #[test]
    fn late_deferred_o1_binding_rebases_pacing_before_worker_reservation() {
        use crate::native_output::DeferredO1BindingResult;
        use crate::native_output::pacing::NativeFramePacing;
        use crate::native_output::presentation::ledger::{
            OutputTransactionLedger, OutputTransactionStateKind,
        };
        use crate::native_output::presentation::transaction::OutputTransaction;
        use crate::native_output::scanout::AtomicEglGbmScanout;
        use oblivion_one::native::scheduler::{NativeFrameScheduler, NativeOutputPacingMode};

        let predecessor_target = predictive_test_target(1, 6_060_606);
        let (mut swapchain, predecessor_token) =
            swapchain_with_submitted_target(predecessor_target);
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("pending predecessor anchor");
        let slot = swapchain
            .acquire_render_slot()
            .expect("deferred render slot");
        let deferred_frame = test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 12_121_212),
            predecessor,
        );
        let deferred_reservation = deferred_frame.reservation;
        swapchain
            .finish_render_owned(deferred_frame)
            .expect("successor B reaches READY while predecessor A is pending");
        let before = swapchain.ready_identity().expect("deferred READY B");
        assert_eq!(before.reservation, deferred_reservation);
        assert_eq!(
            swapchain.deferred_o1_binding_readiness(1),
            DeferredO1BindingReadiness::WaitingForPredecessor
        );
        assert_eq!(
            swapchain
                .ready
                .as_ref()
                .and_then(|frame| frame.deferred_o1_binding_timing),
            None,
            "waiting READY frames have no successful-bind evidence"
        );
        let FramePresentationReservation::DeferredO1(intent) = before.reservation else {
            panic!("successor B starts as DeferredO1");
        };

        let mut output_transactions = OutputTransactionLedger::new_for_output(before.output_id);
        output_transactions
            .insert(
                OutputTransaction::composited_deferred_o1(
                    before.output_id,
                    before.transaction_id,
                    1,
                    now(1),
                    intent,
                    NativeOutputPacingMode::PredictiveTriple,
                    before.frame_id,
                    before.render_generation,
                    before.pool_generation,
                    before.slot,
                    before.framebuffer_id.get(),
                    None,
                    before.protocol_batch_id,
                )
                .expect("DeferredO1 transaction B"),
            )
            .expect("transaction B enters the ledger");
        output_transactions
            .mark_ready_unbound(before.transaction_id, now(2))
            .expect("transaction B reaches ReadyUnbound");
        let transaction_before = output_transactions
            .transaction(before.transaction_id)
            .expect("ReadyUnbound transaction B");
        assert_eq!(
            transaction_before.state().kind(),
            OutputTransactionStateKind::ReadyUnbound
        );
        assert_eq!(
            transaction_before.descriptor().reservation(),
            before.reservation
        );

        let mut frame_pacing = NativeFramePacing::from_env();
        frame_pacing.queue_visual(2, before.render_generation);
        frame_pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
        frame_pacing
            .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
            .expect("successor B creates one Predictive O1 attempt");
        frame_pacing
            .bind_predictive_o1(before)
            .expect("pacing binds B while DeferredO1");
        frame_pacing.note_render_ready();
        frame_pacing.note_ready_frame(3, true);
        frame_pacing.note_predictive_unbound_ready();
        let attempt = frame_pacing
            .ready_predictive_attempt_id()
            .expect("same Predictive O1 attempt remains live");
        assert_eq!(frame_pacing.unsubmitted_physical_identity(), Some(before));
        assert_eq!(
            frame_pacing.predictive_o1_physical_identity_for_test(attempt),
            Some(before),
            "the lifecycle keeps the current DeferredO1 metadata before binding"
        );
        assert_eq!(frame_pacing.worker_reservation_ticket(), None);
        let mut frame_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
        frame_scheduler.note_ready_frame(None);
        assert!(frame_scheduler.ready_frame_queued());
        assert_eq!(frame_scheduler.ready_target(), None);

        complete_physical_predecessor(
            &mut swapchain,
            predecessor_token,
            PrimaryRefreshClaim {
                sequence: 2,
                presentation_time: MonotonicTimestampNs::new(12_121_212),
                clock_generation: 1,
            },
        );
        let compositor_receive_at = now(12_180_000);
        let mut missing_scheduler =
            NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
        assert!(
            AtomicEglGbmScanout::bind_ready_deferred_o1_on_swapchain(
                &mut swapchain,
                &mut output_transactions,
                &mut frame_pacing,
                &mut missing_scheduler,
                1,
                now(12_200_000),
                DeferredO1BindingOrigin::PredecessorPageflip,
                compositor_receive_at,
            )
            .is_err(),
            "late bind requires the existing scheduler READY owner"
        );
        assert_eq!(swapchain.ready_identity(), Some(before));
        assert_eq!(
            swapchain
                .ready
                .as_ref()
                .and_then(|frame| frame.deferred_o1_binding_timing),
            None,
            "failed binding preflight does not attach successful-bind evidence"
        );
        assert_eq!(frame_pacing.unsubmitted_physical_identity(), Some(before));
        assert_eq!(
            output_transactions
                .transaction(before.transaction_id)
                .unwrap()
                .state()
                .kind(),
            OutputTransactionStateKind::ReadyUnbound
        );
        assert!(!missing_scheduler.ready_frame_queued());
        assert_eq!(missing_scheduler.ready_target(), None);
        let advanced_intervals = match AtomicEglGbmScanout::bind_ready_deferred_o1_on_swapchain(
            &mut swapchain,
            &mut output_transactions,
            &mut frame_pacing,
            &mut frame_scheduler,
            1,
            now(12_200_000),
            DeferredO1BindingOrigin::PredecessorPageflip,
            compositor_receive_at,
        )
        .expect("production late-bind entry point succeeds after predecessor pageflip")
        {
            DeferredO1BindingResult::Bound { advanced_intervals } => advanced_intervals,
            result => panic!("expected production late bind, got {result:?}"),
        };
        let after = swapchain.ready_identity().expect("fixed READY B");
        let binding_timing = swapchain
            .ready
            .as_ref()
            .and_then(|frame| frame.deferred_o1_binding_timing)
            .expect("successful physical bind records timing evidence on READY frame");
        assert_eq!(
            binding_timing.origin,
            DeferredO1BindingOrigin::PredecessorPageflip
        );
        assert_eq!(binding_timing.authority_observed_at, compositor_receive_at);
        assert!(binding_timing.bound_committed_at.is_some());
        assert!(matches!(
            AtomicEglGbmScanout::bind_ready_deferred_o1_on_swapchain(
                &mut swapchain,
                &mut output_transactions,
                &mut frame_pacing,
                &mut frame_scheduler,
                1,
                now(12_210_000),
                DeferredO1BindingOrigin::PredecessorPageflip,
                compositor_receive_at,
            )
            .expect("already bound READY frame is not rebound"),
            DeferredO1BindingResult::NotReady
        ));
        assert_eq!(
            swapchain
                .ready
                .as_ref()
                .and_then(|frame| frame.deferred_o1_binding_timing),
            Some(binding_timing),
            "NotReady does not replace successful binding evidence"
        );
        assert!(matches!(
            after.reservation,
            FramePresentationReservation::Fixed(_)
        ));
        let FramePresentationReservation::Fixed(bound_target) = after.reservation else {
            unreachable!();
        };
        assert_eq!(
            frame_scheduler.ready_target(),
            Some(bound_target),
            "the scheduler READY owner follows the production target bind"
        );
        assert_eq!(
            output_transactions
                .transaction(after.transaction_id)
                .expect("transaction B after binding")
                .descriptor()
                .reservation(),
            after.reservation
        );
        assert_eq!(
            frame_pacing.unsubmitted_physical_identity(),
            Some(after),
            "pacing metadata follows the production late bind"
        );
        assert_eq!(OutputFrameKey::from(&before), OutputFrameKey::from(&after));
        let mut wrong_key = after;
        wrong_key.frame_id = wrong_key.frame_id.saturating_add(1);
        assert!(
            frame_pacing
                .prepare_unsubmitted_physical_metadata_rebase(before, wrong_key, advanced_intervals)
                .is_err()
        );
        assert!(
            frame_pacing
                .prepare_unsubmitted_physical_metadata_rebase(after, after, advanced_intervals)
                .is_err(),
            "a non-Deferred source cannot be rebound"
        );
        let mut wrong_lane = before;
        let FramePresentationReservation::DeferredO1(mut wrong_intent) = wrong_lane.reservation
        else {
            unreachable!();
        };
        wrong_intent.predicted_sequence = wrong_intent.predicted_sequence.saturating_add(1);
        wrong_lane.reservation = FramePresentationReservation::DeferredO1(wrong_intent);
        assert_eq!(
            OutputFrameKey::from(&wrong_lane),
            OutputFrameKey::from(&before)
        );
        assert!(
            frame_pacing
                .prepare_unsubmitted_physical_metadata_rebase(wrong_lane, after, advanced_intervals,)
                .is_err(),
            "the live READY lane must match the exact DeferredO1 snapshot"
        );
        let mut other_frame_pacing = NativeFramePacing::from_env();
        let mut other_frame = before;
        other_frame.frame_id = other_frame.frame_id.saturating_add(1);
        other_frame_pacing.queue_visual(3, other_frame.render_generation);
        other_frame_pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
        other_frame_pacing
            .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
            .expect("different frame has its own Predictive O1 attempt");
        other_frame_pacing
            .bind_predictive_o1(other_frame)
            .expect("different frame owns the pacing READY lane");
        other_frame_pacing.note_render_ready();
        other_frame_pacing.note_ready_frame(4, true);
        other_frame_pacing.note_predictive_unbound_ready();
        assert!(
            other_frame_pacing
                .prepare_unsubmitted_physical_metadata_rebase(before, after, advanced_intervals,)
                .is_err(),
            "pacing ownership of another physical frame cannot be rebased"
        );
        let key = OutputFrameKey::from(&before);
        assert_eq!(key, OutputFrameKey::from(&after));
        assert_eq!(before.frame_id, after.frame_id);
        assert_eq!(before.transaction_id, after.transaction_id);
        assert_eq!(before.protocol_batch_id, after.protocol_batch_id);
        assert_eq!(before.slot, after.slot);
        assert_eq!(before.framebuffer_id, after.framebuffer_id);
        assert_eq!(before.render_generation, after.render_generation);
        assert_eq!(before.pool_generation, after.pool_generation);
        assert!(matches!(
            after.reservation,
            FramePresentationReservation::Fixed(_)
        ));
        let transaction = output_transactions
            .transaction(after.transaction_id)
            .expect("Fixed transaction B");
        assert_eq!(
            transaction.state().kind(),
            OutputTransactionStateKind::Ready
        );
        assert_eq!(transaction.descriptor().reservation(), after.reservation);
        assert_eq!(frame_pacing.ready_predictive_attempt_id(), Some(attempt));
        assert_eq!(
            frame_pacing.predictive_o1_physical_identity_for_test(attempt),
            Some(after),
            "Predictive O1 lifecycle metadata follows the same rebase"
        );
        assert_eq!(frame_pacing.predictive_o1_active_entries_for_test(), 1);

        // Continue the exact late-bound frame through the production worker
        // queue transitions and validate the same role at reconfiguration.
        use crate::native_output::runtime::{
            AtomicCommitArbiter, AtomicCommitKind, NativeFrameSceneSnapshot, NativeSceneHistory,
            validate_reconfiguration_frame_ownership_for_swapchain,
            validate_reconfiguration_frame_ownership_for_swapchain_with_arbiter,
        };
        use crate::native_output::{NativeCursorDamageBounds, NativeSceneSnapshot};
        use oblivion_one::compositor::PresentationFrameSnapshot;
        use oblivion_one::native::OutputEpochId;
        use oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot;

        let output_id = after.output_id;
        let make_scene = |frame_id, render_generation| NativeFrameSceneSnapshot {
            output_id,
            frame_id,
            render_generation,
            scene: NativeSceneSnapshot::from_surfaces_with_scene_nodes(&[], &[], Vec::new(), &[]),
            cursor_damage: NativeCursorDamageBounds::default(),
            presentation: PresentationFrameSnapshot::empty_for_output(output_id),
            lifecycle: LifecycleFrameSnapshot::default(),
            canonical_scene_evidence: None,
            window_exit_evidence: Vec::new(),
        };
        let mut scene_history = NativeSceneHistory::new(make_scene(0, 0));
        assert!(scene_history.replace_ready(make_scene(after.frame_id, after.render_generation)));
        let mut pre_r17_scheduler =
            NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
        pre_r17_scheduler.note_ready_frame(None);
        let pre_r17_error = validate_reconfiguration_frame_ownership_for_swapchain(
            &swapchain,
            OutputEpochId::initial(),
            &scene_history,
            &frame_pacing,
            &pre_r17_scheduler,
            &output_transactions,
        )
        .expect_err("the pre-R1.7 scheduler metadata is stale after physical late binding");
        assert_eq!(
            pre_r17_error.to_string(),
            "unsubmitted READY disagrees with scheduler READY ownership"
        );
        // A render-worker READY makes no scheduler timing claim; it must not
        // be mistaken for the stale metadata above when output reconfigures.
        let mut worker_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
        worker_scheduler.note_untimed_ready_frame();
        validate_reconfiguration_frame_ownership_for_swapchain(
            &swapchain,
            OutputEpochId::initial(),
            &scene_history,
            &frame_pacing,
            &worker_scheduler,
            &output_transactions,
        )
        .expect("an untimed worker READY retires against its physical reservation");
        validate_reconfiguration_frame_ownership_for_swapchain(
            &swapchain,
            OutputEpochId::initial(),
            &scene_history,
            &frame_pacing,
            &frame_scheduler,
            &output_transactions,
        )
        .expect("strict READY validation accepts the atomic late-bound owners");
        let frozen_scene = scene_history
            .ready_snapshot_for_test()
            .expect("scene is frozen before worker admission")
            .clone();
        let FramePresentationReservation::Fixed(target) = after.reservation else {
            panic!("late binding produces a Fixed target");
        };
        assert_eq!(frame_scheduler.ready_target(), Some(target));
        let ticket = frame_pacing
            .reserve_worker_submission(true)
            .expect("worker pacing reservation succeeds")
            .expect("worker ticket for READY B");
        assert!(ticket.ready_submit());
        assert_eq!(ticket.physical_key(), Some(key));
        assert_eq!(
            ticket.physical_identity(),
            Some(after),
            "worker ticket must carry the Fixed snapshot created by late binding"
        );
        assert_eq!(
            ticket.physical_key(),
            Some(OutputFrameKey::from(&before)),
            "ticket keeps the stable key across the reservation metadata change"
        );
        assert!(
            frame_pacing
                .validate_worker_queued_physical_owner(ticket, before)
                .is_err(),
            "matching stable key does not excuse stale DeferredO1 ticket metadata"
        );

        let token = PageFlipToken::new(903).expect("worker token");
        let queued_at = now(12_300_000);
        output_transactions
            .mark_queued(after.transaction_id, 1, queued_at)
            .expect("transaction moves to Queued");
        let (worker_fence, mut cursor_owner) = swapchain
            .take_ready_for_worker(token, queued_at)
            .expect("Fixed physical READY moves to worker_queued");
        scene_history
            .queue_submission_or_error(token.get())
            .expect("the exact READY scene moves to submitted[token]");
        frame_scheduler.consume_ready_frame();
        let kind = AtomicCommitKind::CompositedPrimary {
            transaction_id: after.transaction_id,
            frame_id: after.frame_id,
            framebuffer_id: after.framebuffer_id.get(),
        };
        let mut arbiter = AtomicCommitArbiter::new();
        arbiter
            .reserve_worker_queued(token, 1, 7, kind, queued_at.get())
            .expect("Atomic arbiter owns the same worker token and transaction");
        assert_eq!(swapchain.ready_identity(), None);
        assert_eq!(
            swapchain
                .worker_queued_identity()
                .map(|queued| queued.frame),
            Some(after)
        );
        assert_eq!(
            swapchain
                .worker_queued
                .as_ref()
                .and_then(|queued| queued.frame.deferred_o1_binding_timing),
            Some(binding_timing)
        );
        assert_eq!(
            scene_history.submitted_identity(token.get()),
            Some((after.output_id, after.frame_id, after.render_generation))
        );
        assert!(!frame_scheduler.ready_frame_queued());
        validate_reconfiguration_frame_ownership_for_swapchain_with_arbiter(
            &swapchain,
            OutputEpochId::initial(),
            7,
            &scene_history,
            &frame_pacing,
            &frame_scheduler,
            &arbiter,
            &output_transactions,
        )
        .expect("Fixed worker ownership is valid but not quiescent");
        let boundary = crate::native_output::NativeOutputReconfigurationBoundary {
            worker_queued_next_owned: true,
            atomic_commit_arbiter_owned: true,
            presentation_transaction_owned: true,
            pacing_worker_reservation_owned: true,
            ..crate::native_output::NativeOutputReconfigurationBoundary::default()
        };
        assert!(!boundary.is_safe());
        assert!(!boundary.is_safe_to_retire_unsubmitted_ready_frame());
        assert_eq!(frame_pacing.worker_reservation_ticket(), Some(ticket));

        // A validation-base invalidation must return this exact late-bound
        // frame and frozen scene from WORKER_QUEUED to READY.
        use crate::native_output::runtime::{
            ExplicitWorkerReplanRequest, preflight_explicit_worker_replan,
            restore_explicit_worker_replan,
        };
        let mut submission_fence = Some(worker_fence);
        let replan = preflight_explicit_worker_replan(
            &swapchain,
            ExplicitWorkerReplanRequest {
                output_id: after.output_id,
                output_epoch: OutputEpochId::initial(),
                crtc_id: 7,
                transaction_id: after.transaction_id,
                token,
                kind,
                frame_id: after.frame_id,
                framebuffer_id: after.framebuffer_id.get(),
                reservation: after.reservation,
                queued_at,
                ready_submit: ticket.ready_submit(),
                pacing_ticket: Some(ticket),
                submission_fence_available: true,
            },
            &scene_history,
            &frame_pacing,
            &frame_scheduler,
            &arbiter,
            &output_transactions,
        )
        .expect("late-bound Fixed worker owner preflights for reversible replan");
        restore_explicit_worker_replan(
            replan,
            &mut swapchain,
            &mut submission_fence,
            &mut cursor_owner,
            &mut scene_history,
            &mut frame_pacing,
            &mut frame_scheduler,
            &mut arbiter,
            &mut output_transactions,
            queued_at.get(),
        )
        .expect("production replan restores every exact READY owner");
        assert_eq!(swapchain.ready_identity(), Some(after));
        assert_eq!(swapchain.worker_queued_identity(), None);
        assert_eq!(
            swapchain
                .ready
                .as_ref()
                .and_then(|frame| frame.deferred_o1_binding_timing),
            Some(binding_timing)
        );
        assert_eq!(scene_history.ready_snapshot_for_test(), Some(&frozen_scene));
        assert_eq!(scene_history.submitted_identity(token.get()), None);
        assert_eq!(frame_pacing.unsubmitted_physical_identity(), Some(after));
        assert_eq!(frame_pacing.worker_reservation_ticket(), None);
        assert_eq!(frame_pacing.ready_predictive_attempt_id(), Some(attempt));
        assert_eq!(
            frame_pacing.predictive_o1_physical_identity_for_test(attempt),
            Some(after)
        );
        assert_eq!(frame_pacing.predictive_o1_active_entries_for_test(), 1);
        assert!(frame_scheduler.ready_frame_queued());
        assert_eq!(arbiter.worker_queued_token(), None);
        assert_eq!(
            output_transactions
                .transaction(after.transaction_id)
                .expect("replanned transaction")
                .state()
                .kind(),
            OutputTransactionStateKind::Ready
        );
        validate_reconfiguration_frame_ownership_for_swapchain(
            &swapchain,
            OutputEpochId::initial(),
            &scene_history,
            &frame_pacing,
            &frame_scheduler,
            &output_transactions,
        )
        .expect("strict READY validation accepts the restored Fixed frame");
        assert!(submission_fence.is_none());
        assert_eq!(frame_pacing.predictive_o1_created, 1);
        assert_eq!(frame_pacing.predictive_o1_invalid_stage_transitions, 0);

        let pending_token = PageFlipToken::new(904).expect("pending frame token");
        let pending_queued_at = now(12_300_000);
        let (render_fence, cursor_owner) = swapchain
            .take_ready_for_worker(pending_token, pending_queued_at)
            .expect("the same fixed READY frame queues again after replan");
        drop(render_fence);
        drop(cursor_owner);
        assert_eq!(
            swapchain
                .worker_queued
                .as_ref()
                .and_then(|queued| queued.frame.deferred_o1_binding_timing),
            Some(binding_timing)
        );
        swapchain
            .promote_worker_queued(pending_token, None, now(12_400_000), now(12_500_000))
            .expect("worker success moves the exact frame to pending");
        assert_eq!(
            swapchain
                .pending
                .as_ref()
                .map(|pending| pending.frame.deferred_o1_binding_timing),
            Some(Some(binding_timing))
        );
        let completed = swapchain
            .complete_pageflip(pending_token, 1)
            .expect("the same physical frame completes pageflip");
        assert_eq!(OutputFrameKey::from(&completed.frame), key);
        assert_eq!(
            completed.frame.deferred_o1_binding_timing,
            Some(binding_timing)
        );
    }
    #[test]
    fn deferred_o1_skips_an_already_impossible_successor() {
        let predecessor_target = predictive_test_target(1, 6_060_606);
        let (mut swapchain, predecessor_token) =
            swapchain_with_submitted_target(predecessor_target);
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("pending predecessor anchor");
        let slot = swapchain
            .acquire_render_slot()
            .expect("deferred render slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                slot,
                predictive_test_target(2, 12_121_212),
                predecessor,
            ))
            .expect("deferred frame becomes ready");
        complete_physical_predecessor(
            &mut swapchain,
            predecessor_token,
            PrimaryRefreshClaim {
                sequence: 2,
                presentation_time: MonotonicTimestampNs::new(12_121_212),
                clock_generation: 1,
            },
        );

        let (_, target, _, advanced_intervals) = swapchain
            .deferred_o1_binding_candidate(1, now(18_200_000))
            .expect("binding candidate lookup")
            .expect("deferred frame should skip stale successor");
        assert_eq!(target.physical_claim().sequence, 4);
        assert_eq!(advanced_intervals, 1);
    }

    #[test]
    fn deferred_o1_jumps_to_first_viable_successor_after_long_delay() {
        let interval = 6_060_606_u64;
        let predecessor_target = predictive_test_target(1, interval);
        let (mut swapchain, predecessor_token) =
            swapchain_with_submitted_target(predecessor_target);
        let predecessor = swapchain.deferred_o1_predecessor().unwrap();
        let slot = swapchain.acquire_render_slot().unwrap();
        let mut frame = test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 2 * interval),
            predecessor,
        );
        let guard = 200_000;
        frame.presentation_timing = KmsPresentationTiming::Fixed(
            KmsSubmitWindow::try_new(2 * interval, interval, 250_000, guard).unwrap(),
        );
        swapchain.finish_render_owned(frame).unwrap();
        complete_physical_predecessor(
            &mut swapchain,
            predecessor_token,
            PrimaryRefreshClaim {
                sequence: 1,
                presentation_time: now(interval),
                clock_generation: 1,
            },
        );

        for (sequence, offset) in [(2_u64, 0_u64), (2, 1), (1_000_002, 0), (1_000_002, 1)] {
            let bind_ns = sequence * interval - guard + offset;
            let (_, target, window, advanced) = swapchain
                .deferred_o1_binding_candidate(1, now(bind_ns))
                .unwrap()
                .unwrap();
            let expected = sequence + offset;
            assert_eq!(target.sequence, expected);
            assert_eq!(target.presentation_time.get(), expected * interval);
            assert_eq!(advanced, expected - 2);
            assert!(window.commit_complete_deadline_ns() >= bind_ns);
            if expected > 2 {
                assert!((expected - 1) * interval - guard < bind_ns);
            }
            assert_eq!(window.apply_guard_ns(), guard);
        }
        assert!(
            swapchain
                .deferred_o1_binding_candidate(1, now(u64::MAX))
                .is_err()
        );
    }

    #[test]
    fn deferred_o1_survives_multi_refresh_predecessor_miss() {
        let predecessor_target = predictive_test_target(1, 6_060_606);
        let predecessor_claim = PrimaryRefreshClaim {
            sequence: 3,
            presentation_time: MonotonicTimestampNs::new(18_181_818),
            clock_generation: 1,
        };
        let (mut swapchain, predecessor_token) =
            swapchain_with_submitted_target(predecessor_target);
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("pending predecessor anchor");
        let slot = swapchain
            .acquire_render_slot()
            .expect("deferred render slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                slot,
                predictive_test_target(2, 12_121_212),
                predecessor,
            ))
            .expect("deferred frame becomes ready");

        complete_physical_predecessor(&mut swapchain, predecessor_token, predecessor_claim);
        let (_, target, _, advanced_intervals) = swapchain
            .deferred_o1_binding_candidate(1, now(18_200_000))
            .expect("binding candidate lookup")
            .expect("deferred frame should bind after a multi-refresh miss");
        assert_eq!(target.physical_claim().sequence, 4);
        assert_eq!(advanced_intervals, 0);
    }

    #[test]
    fn deferred_o1_waits_for_live_pending_predecessor() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");

        let first_slot = swapchain.acquire_render_slot().expect("first slot");
        swapchain
            .finish_render_owned(test_frame(
                &swapchain,
                first_slot,
                predictive_test_target(1, 6_060_606),
            ))
            .expect("first frame ready");
        let first_token = PageFlipToken::new(10).expect("first token");
        swapchain
            .submit_ready(first_token, None)
            .expect("first frame submits");
        complete_physical_predecessor(
            &mut swapchain,
            first_token,
            PrimaryRefreshClaim {
                sequence: 1,
                presentation_time: MonotonicTimestampNs::new(6_060_606),
                clock_generation: 1,
            },
        );

        let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
        swapchain
            .finish_render_owned(test_frame(
                &swapchain,
                predecessor_slot,
                predictive_test_target(2, 12_121_212),
            ))
            .expect("predecessor ready");
        let predecessor_token = PageFlipToken::new(11).expect("predecessor token");
        swapchain
            .submit_ready(predecessor_token, None)
            .expect("predecessor submits");
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("live pending predecessor");

        let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                successor_slot,
                predictive_test_target(3, 18_181_818),
                predecessor,
            ))
            .expect("successor becomes ready before predecessor pageflip");

        assert_eq!(swapchain.deferred_o1_binding_failure(1), None);
        assert_eq!(
            swapchain.deferred_o1_binding_readiness(1),
            DeferredO1BindingReadiness::WaitingForPredecessor
        );
        let ready_identity = swapchain
            .ready_identity()
            .expect("ready successor identity");
        for attempt in 0..3 {
            assert_eq!(
                swapchain.deferred_o1_binding_readiness(1),
                DeferredO1BindingReadiness::WaitingForPredecessor
            );
            assert_eq!(swapchain.deferred_o1_binding_failure(1), None);
            assert!(
                swapchain
                    .deferred_o1_binding_candidate(1, now(18_000_000 + attempt))
                    .expect("waiting candidate lookup")
                    .is_none()
            );
            assert_eq!(swapchain.ready_identity(), Some(ready_identity));
        }
        assert!(swapchain.ready_is_deferred_o1());
        assert!(
            swapchain
                .ready_identity()
                .expect("ready successor")
                .reservation
                .is_deferred_o1()
        );
        assert!(
            swapchain
                .take_ready_for_worker(PageFlipToken::new(12).expect("worker token"), now(1))
                .is_err()
        );
        assert!(swapchain.take_ready_for_submission().is_err());
        assert!(
            swapchain
                .suspend_abandon_ready()
                .expect("waiting successor terminal settlement")
        );
        assert!(swapchain.ready_identity().is_none());
        assert_eq!(swapchain.quarantine_slot_id(), None);
        assert!(
            swapchain
                .take_suspended_frame()
                .expect("abandoned waiting successor")
                .is_deferred_o1()
        );
        swapchain
            .recover_suspended_slot(true)
            .expect("waiting successor suspend recovery");
        assert_eq!(swapchain.quarantine_slot_id(), None);
        assert_eq!(swapchain.pending_token(), Some(predecessor_token));
        assert_eq!(swapchain.worker_queued_token(), None);
    }

    #[test]
    fn deferred_o1_waits_for_live_worker_queued_predecessor() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");

        let first_slot = swapchain.acquire_render_slot().expect("first slot");
        swapchain
            .finish_render_owned(test_frame(
                &swapchain,
                first_slot,
                predictive_test_target(1, 6_060_606),
            ))
            .expect("first frame ready");
        let first_token = PageFlipToken::new(20).expect("first token");
        swapchain
            .submit_ready(first_token, None)
            .expect("first frame submits");
        complete_physical_predecessor(
            &mut swapchain,
            first_token,
            PrimaryRefreshClaim {
                sequence: 1,
                presentation_time: MonotonicTimestampNs::new(6_060_606),
                clock_generation: 1,
            },
        );

        let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
        swapchain
            .finish_render_owned(test_frame(
                &swapchain,
                predecessor_slot,
                predictive_test_target(2, 12_121_212),
            ))
            .expect("predecessor ready");
        let predecessor_token = PageFlipToken::new(21).expect("predecessor token");
        swapchain
            .take_ready_for_worker(predecessor_token, now(12_000_000))
            .expect("predecessor enters worker queue");
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("live worker-queued predecessor");

        let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                successor_slot,
                predictive_test_target(3, 18_181_818),
                predecessor,
            ))
            .expect("successor becomes ready before worker promotion");

        assert_eq!(
            swapchain.deferred_o1_binding_readiness(1),
            DeferredO1BindingReadiness::WaitingForPredecessor
        );
        assert!(
            swapchain
                .deferred_o1_binding_candidate(1, now(18_000_000))
                .expect("waiting candidate lookup")
                .is_none()
        );
        assert!(swapchain.ready_is_deferred_o1());
        assert_eq!(swapchain.worker_queued_token(), Some(predecessor_token));
    }

    #[test]
    fn deferred_o1_binds_when_predecessor_presents_before_render_completion() {
        use crate::native_output::DeferredO1BindingResult;
        use crate::native_output::pacing::NativeFramePacing;
        use crate::native_output::presentation::ledger::OutputTransactionLedger;
        use crate::native_output::presentation::transaction::OutputTransaction;
        use crate::native_output::scanout::AtomicEglGbmScanout;
        use oblivion_one::native::scheduler::{NativeFrameScheduler, NativeOutputPacingMode};

        let predecessor_claim = PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(12_121_212),
            clock_generation: 1,
        };
        let (mut swapchain, predecessor_token) =
            swapchain_with_submitted_target(predictive_test_target(1, 6_060_606));
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("pending predecessor anchor");
        complete_physical_predecessor(&mut swapchain, predecessor_token, predecessor_claim);

        let slot = swapchain
            .acquire_render_slot()
            .expect("deferred render slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                slot,
                predictive_test_target(2, 12_121_212),
                predecessor,
            ))
            .expect("deferred render completes after predecessor pageflip");
        let before = swapchain.ready_identity().expect("deferred READY frame");
        let FramePresentationReservation::DeferredO1(intent) = before.reservation else {
            panic!("the frame remains Deferred O1 until the successful bind");
        };
        let mut output_transactions = OutputTransactionLedger::new_for_output(before.output_id);
        output_transactions
            .insert(
                OutputTransaction::composited_deferred_o1(
                    before.output_id,
                    before.transaction_id,
                    1,
                    now(1),
                    intent,
                    NativeOutputPacingMode::PredictiveTriple,
                    before.frame_id,
                    before.render_generation,
                    before.pool_generation,
                    before.slot,
                    before.framebuffer_id.get(),
                    None,
                    before.protocol_batch_id,
                )
                .expect("Deferred O1 transaction"),
            )
            .expect("transaction enters ledger");
        output_transactions
            .mark_ready_unbound(before.transaction_id, now(2))
            .expect("transaction reaches ReadyUnbound");
        let mut frame_pacing = NativeFramePacing::from_env();
        frame_pacing.queue_visual(2, before.render_generation);
        frame_pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
        frame_pacing
            .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
            .expect("render-completion O1 attempt");
        frame_pacing
            .bind_predictive_o1(before)
            .expect("pacing owns the exact deferred frame");
        frame_pacing.note_render_ready();
        frame_pacing.note_ready_frame(3, true);
        frame_pacing.note_predictive_unbound_ready();
        let mut frame_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
        frame_scheduler.note_ready_frame(None);
        let rendered_at = now(12_150_000);
        let result = AtomicEglGbmScanout::bind_ready_deferred_o1_on_swapchain(
            &mut swapchain,
            &mut output_transactions,
            &mut frame_pacing,
            &mut frame_scheduler,
            1,
            rendered_at,
            DeferredO1BindingOrigin::RenderCompletion,
            rendered_at,
        )
        .expect("render-completion bind uses existing predecessor authority");
        assert!(matches!(result, DeferredO1BindingResult::Bound { .. }));
        let FramePresentationReservation::Fixed(target) = swapchain
            .ready_identity()
            .expect("bound READY frame")
            .reservation
        else {
            panic!("successful render-completion binding fixes the target");
        };
        let timing = swapchain
            .ready
            .as_ref()
            .and_then(|frame| frame.deferred_o1_binding_timing)
            .expect("render-completion bind records frame timing evidence");
        assert_eq!(timing.origin, DeferredO1BindingOrigin::RenderCompletion);
        assert_eq!(timing.authority_observed_at, rendered_at);
        assert!(timing.bound_committed_at.is_some());
        assert_eq!(target.physical_claim().sequence, 3);
    }

    #[test]
    fn unbound_o1_is_not_an_overtake_owner_or_submit_candidate() {
        let (mut swapchain, _predecessor_token) =
            swapchain_with_submitted_target(predictive_test_target(1, 6_060_606));
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("pending predecessor anchor");
        let slot = swapchain
            .acquire_render_slot()
            .expect("deferred render slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                slot,
                predictive_test_target(2, 12_121_212),
                predecessor,
            ))
            .expect("deferred frame becomes ready");
        let actual_claim = PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(12_121_212),
            clock_generation: 1,
        };
        assert_eq!(
            swapchain.revalidate_physical_primary_presentation(actual_claim),
            PhysicalPrimaryClaimRevalidation::Valid
        );
        assert!(
            swapchain
                .take_ready_for_worker(PageFlipToken::new(99).expect("worker token"), now(1))
                .is_err()
        );
        assert!(swapchain.take_ready_for_submission().is_err());
        assert!(swapchain.ready_is_deferred_o1());
    }

    #[test]
    fn deferred_o1_rejects_stale_predecessor_identity() {
        let (mut swapchain, predecessor_token) =
            swapchain_with_submitted_target(predictive_test_target(1, 6_060_606));
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("pending predecessor anchor");
        let slot = swapchain
            .acquire_render_slot()
            .expect("deferred render slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                slot,
                predictive_test_target(2, 12_121_212),
                predecessor,
            ))
            .expect("deferred frame becomes ready");
        let claim = PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(12_121_212),
            clock_generation: 1,
        };
        complete_physical_predecessor(&mut swapchain, predecessor_token, claim);
        swapchain.last_presented_primary_anchor = Some((
            O1PredecessorAnchor {
                frame_id: predecessor.frame_id.saturating_add(1),
                ..predecessor
            },
            claim,
        ));
        assert_eq!(
            swapchain.deferred_o1_binding_readiness(1),
            DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::IdentityMismatch)
        );
        assert_eq!(
            swapchain.deferred_o1_binding_failure(1),
            Some(DeferredO1BindingFailure::IdentityMismatch)
        );
        assert!(swapchain.ready_is_deferred_o1());
        assert_eq!(
            swapchain
                .ready
                .as_ref()
                .and_then(|frame| frame.deferred_o1_binding_timing),
            None,
            "stale predecessor ownership does not attach binding evidence"
        );
    }

    #[test]
    fn deferred_o1_rejects_stale_output_generation() {
        let (mut swapchain, predecessor_token) =
            swapchain_with_submitted_target(predictive_test_target(1, 6_060_606));
        let predecessor = swapchain
            .deferred_o1_predecessor()
            .expect("pending predecessor anchor");
        let slot = swapchain
            .acquire_render_slot()
            .expect("deferred render slot");
        swapchain
            .finish_render_owned(test_deferred_frame(
                &swapchain,
                slot,
                predictive_test_target(2, 12_121_212),
                predecessor,
            ))
            .expect("deferred frame becomes ready");
        complete_physical_predecessor(
            &mut swapchain,
            predecessor_token,
            PrimaryRefreshClaim {
                sequence: 2,
                presentation_time: MonotonicTimestampNs::new(12_121_212),
                clock_generation: 1,
            },
        );
        assert_eq!(
            swapchain.deferred_o1_binding_failure(2),
            Some(DeferredO1BindingFailure::GenerationMismatch)
        );
        assert!(swapchain.ready_is_deferred_o1());
        assert_eq!(
            swapchain
                .ready
                .as_ref()
                .and_then(|frame| frame.deferred_o1_binding_timing),
            None,
            "stale generation ownership does not attach binding evidence"
        );
    }

    #[test]
    fn reserved_claim_order_is_rejected_even_when_metadata_looks_later() {
        let predecessor_claim = PrimaryRefreshClaim {
            sequence: 4,
            presentation_time: MonotonicTimestampNs::new(40),
            clock_generation: 1,
        };
        let (mut swapchain, _) = swapchain_with_submitted_claim(predecessor_claim);
        let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
        let successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);

        let error = swapchain
            .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
            .expect_err("a reserved successor behind its predecessor must be rejected");
        assert!(error.to_string().contains("physical claim"));
    }

    #[test]
    fn duplicate_physical_claim_is_rejected() {
        let predecessor_claim = PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(20),
            clock_generation: 1,
        };
        let (mut swapchain, _) = swapchain_with_submitted_claim(predecessor_claim);
        let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
        let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
        successor.physical_claim = predecessor_claim;

        let error = swapchain
            .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
            .expect_err("two live frames cannot claim the same physical refresh");
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn physical_claim_revalidation_classifies_generation_and_regression_violations() {
        let claim = PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(20),
            clock_generation: 1,
        };
        let (mut swapchain, predecessor_token) = swapchain_with_submitted_claim(claim);

        assert_eq!(
            swapchain.revalidate_physical_primary_presentation(PrimaryRefreshClaim {
                clock_generation: 2,
                ..claim
            }),
            PhysicalPrimaryClaimRevalidation::Fatal(
                PhysicalPrimaryClaimViolation::GenerationMismatch
            )
        );
        swapchain
            .complete_pageflip(predecessor_token, 1)
            .expect("predecessor pageflip");
        swapchain
            .note_physical_primary_presentation(claim)
            .expect("first physical claim");
        assert_eq!(
            swapchain.revalidate_physical_primary_presentation(claim),
            PhysicalPrimaryClaimRevalidation::Fatal(PhysicalPrimaryClaimViolation::Regression)
        );
    }

    #[test]
    fn pending_claim_allows_physical_pageflip_before_predicted_time() {
        let claim = PrimaryRefreshClaim {
            sequence: 1,
            presentation_time: MonotonicTimestampNs::new(20),
            clock_generation: 1,
        };
        let target = test_target(1, 20, PresentationTargetReason::Normal);
        let (mut swapchain, predecessor_token) = swapchain_with_submitted_target(target);

        let actual_claim = PrimaryRefreshClaim {
            presentation_time: MonotonicTimestampNs::new(10),
            ..claim
        };
        assert_eq!(
            swapchain.revalidate_physical_primary_presentation(actual_claim),
            PhysicalPrimaryClaimRevalidation::Valid
        );
        swapchain
            .complete_pageflip(predecessor_token, 1)
            .expect("pending predecessor pageflip");
        swapchain
            .note_physical_primary_presentation(actual_claim)
            .expect("first physical claim");
    }

    #[test]
    fn physical_predecessor_miss_revalidates_ready_without_mutating_its_claim() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");

        let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
        let mut predecessor = test_target(4, 40, PresentationTargetReason::ReactiveDouble);
        predecessor.physical_claim = PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(20),
            clock_generation: 1,
        };
        swapchain
            .finish_render_owned(test_frame(&swapchain, predecessor_slot, predecessor))
            .expect("predecessor ready");
        let predecessor_token = PageFlipToken::new(20).expect("predecessor token");
        swapchain
            .submit_ready(predecessor_token, None)
            .expect("predecessor submitted");

        let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
        let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
        successor.physical_claim = PrimaryRefreshClaim {
            sequence: 3,
            presentation_time: MonotonicTimestampNs::new(30),
            clock_generation: 1,
        };
        swapchain
            .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
            .expect("successor ready");
        let ready_before_miss = swapchain.ready_identity().expect("ready identity");
        swapchain
            .complete_pageflip(predecessor_token, 1)
            .expect("predecessor pageflip");

        let result = swapchain.revalidate_physical_primary_presentation(PrimaryRefreshClaim {
            sequence: 3,
            presentation_time: MonotonicTimestampNs::new(30),
            clock_generation: 1,
        });
        assert_eq!(
            result,
            PhysicalPrimaryClaimRevalidation::OvertakesReady {
                owner: ready_before_miss
            }
        );
        assert_eq!(swapchain.ready_identity(), Some(ready_before_miss));
    }

    #[test]
    fn physical_predecessor_miss_revalidates_worker_claim_without_duplicate_submit() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");

        let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
        let mut predecessor = test_target(4, 40, PresentationTargetReason::ReactiveDouble);
        predecessor.physical_claim = PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(20),
            clock_generation: 1,
        };
        swapchain
            .finish_render_owned(test_frame(&swapchain, predecessor_slot, predecessor))
            .expect("predecessor ready");
        let predecessor_token = PageFlipToken::new(21).expect("predecessor token");
        swapchain
            .submit_ready(predecessor_token, None)
            .expect("predecessor submitted");

        let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
        let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
        successor.physical_claim = PrimaryRefreshClaim {
            sequence: 3,
            presentation_time: MonotonicTimestampNs::new(30),
            clock_generation: 1,
        };
        swapchain
            .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
            .expect("successor ready");
        swapchain
            .take_ready_for_worker(PageFlipToken::new(22).expect("worker token"), now(1))
            .expect("successor worker queued");
        let worker_before_miss = swapchain.worker_queued_identity().expect("worker identity");

        let result = swapchain.revalidate_physical_primary_presentation(PrimaryRefreshClaim {
            sequence: 3,
            presentation_time: MonotonicTimestampNs::new(30),
            clock_generation: 1,
        });
        assert_eq!(
            result,
            PhysicalPrimaryClaimRevalidation::OvertakesWorkerQueued {
                owner: worker_before_miss
            }
        );
        assert_eq!(swapchain.worker_queued_identity(), Some(worker_before_miss));
    }

    #[test]
    fn quarantined_successor_does_not_block_predecessor_pageflip_completion() {
        let predecessor_claim = PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(20),
            clock_generation: 1,
        };
        let (mut swapchain, predecessor_token) = swapchain_with_submitted_claim(predecessor_claim);
        let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
        let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
        successor.physical_claim = PrimaryRefreshClaim {
            sequence: 3,
            presentation_time: MonotonicTimestampNs::new(30),
            clock_generation: 1,
        };
        swapchain
            .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
            .expect("successor ready");
        let successor_token = PageFlipToken::new(22).expect("successor token");
        swapchain
            .take_ready_for_worker(successor_token, now(1))
            .expect("successor worker queued");
        swapchain
            .suspend_abandon_worker_queued(successor_token)
            .expect("successor quarantined");

        swapchain
            .complete_pageflip(predecessor_token, 1)
            .expect("predecessor pageflip remains completable");
    }

    fn swapchain_with_submitted_claim(
        claim: PrimaryRefreshClaim,
    ) -> (AtomicOutputSwapchain, PageFlipToken) {
        let mut predecessor = test_target(
            claim.sequence,
            claim.presentation_time.get(),
            PresentationTargetReason::PredictedPressure,
        );
        predecessor.physical_claim = claim;
        swapchain_with_submitted_target(predecessor)
    }

    fn swapchain_with_submitted_target(
        predecessor: PresentationTarget,
    ) -> (AtomicOutputSwapchain, PageFlipToken) {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            1,
        )
        .expect("test swapchain");
        let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
        swapchain
            .finish_render_owned(test_frame(&swapchain, predecessor_slot, predecessor))
            .expect("predecessor ready");
        let token = PageFlipToken::new(30).expect("predecessor token");
        swapchain
            .submit_ready(token, None)
            .expect("predecessor submits");
        (swapchain, token)
    }

    const fn now(value: u64) -> MonotonicTimestampNs {
        MonotonicTimestampNs::new(value)
    }

    #[test]
    fn residency_summary_protects_the_current_scanout_slot() {
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ])
        .expect("test slots");
        let swapchain = AtomicOutputSwapchain::from_presented_slots(
            slots,
            OutputSlotId::new(0).expect("current slot"),
            9,
        )
        .expect("test swapchain");
        let states = [
            OutputSlotId::new(0).expect("slot 0"),
            OutputSlotId::new(1).expect("slot 1"),
            OutputSlotId::new(2).expect("slot 2"),
        ]
        .map(|slot| swapchain.residency_protection(slot));
        let summary = crate::gpu_residency::output_pool_domain_snapshot(9, 10, 10, states);

        assert_eq!(summary.resource_count, 3);
        assert_eq!(summary.pinned_count, 1);
        assert_eq!(summary.active_count, 1);
        assert_eq!(summary.fixed_pool_reusable_count, 2);
        assert_eq!(summary.reusable_count, 0);
        assert_eq!(summary.compositor_owned_estimated_bytes, 3 * 10 * 10 * 4);
    }
}
