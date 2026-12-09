#![allow(dead_code)]

use std::{collections::HashMap, fmt, num::NonZeroU64};

use oblivion_one::compositor::{
    CompositorFrameBatchId, DirectScanoutSceneCandidate, DrmContentType, OutputPresentationMode,
    SurfaceDamagePresentation, SurfacePresentationCommitKey,
};
use oblivion_one::core::OutputId;
use oblivion_one::native::buffering::{PresentationOpportunity, PresentationOpportunityId};
use oblivion_one::native::kms::PageFlipToken;
use oblivion_one::native::kms::{AtomicCursorVisualState, AtomicPlaneGeometry};
use oblivion_one::native::presentation_deadline::{
    MonotonicTimestampNs, PresentationTarget, PresentationTargetReason, PrimaryRefreshClaim,
    TargetSelectionEvidence,
};
use oblivion_one::native::presentation_timing::PresentationTiming;
use oblivion_one::native::scheduler::NativeOutputPacingMode;

use super::async_validation::CompositedPresentationValidationKey;
use super::plane::{CursorSidecarId, PlaneWriteSet, PlaneStateRevision};
use crate::native_output::scanout::{CursorContentKey, OutputSlotId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ContentEpochId(NonZeroU64);

impl ContentEpochId {
    pub(crate) const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    #[allow(dead_code)]
    pub(crate) const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct OutputTransactionId(NonZeroU64);

impl OutputTransactionId {
    #[cfg(test)]
    pub(crate) const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    pub(crate) const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputTransactionAllocator {
    next: NonZeroU64,
    exhausted: bool,
}

impl Default for OutputTransactionAllocator {
    fn default() -> Self {
        Self {
            next: NonZeroU64::MIN,
            exhausted: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionAllocationError {
    Exhausted,
}

impl fmt::Display for OutputTransactionAllocationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for OutputTransactionAllocationError {}

impl OutputTransactionAllocator {
    pub(crate) fn allocate(
        &mut self,
    ) -> Result<OutputTransactionId, OutputTransactionAllocationError> {
        if self.exhausted {
            return Err(OutputTransactionAllocationError::Exhausted);
        }
        let id = OutputTransactionId(self.next);
        if id.0.get() == u64::MAX {
            self.exhausted = true;
        } else {
            self.next = NonZeroU64::new(id.0.get() + 1).expect("increment remains nonzero");
        }
        Ok(id)
    }

    #[cfg(test)]
    pub(crate) const fn with_next(next: NonZeroU64) -> Self {
        Self {
            next,
            exhausted: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionBuildError {
    InvalidOverlayDelta,
    ZeroOutputGeneration,
    MissingFrameBatch,
    MissingDirectSurface,
    DirectPrimaryForCompositedContent,
    CompositorPrimaryForDirectContent,
    ChangedPrimaryForPlaneDelta,
    FrameBatchForPlaneDelta,
    DirectSurfaceForCompositedContent,
    DirectSurfaceForPlaneDelta,
    VrrCannotUseDeferredO1,
    InvalidDeferredVrrIdentity,
    VariableRequiresAdaptiveSync,
    UnboundDirectReservation,
    PresentationFeedbackBatchForCompatibilityImmediate,
    /// Two overlay assignments name the same hardware plane.
    DuplicateOverlayPlane,
    /// An overlay assignment carries framebuffer ID zero (which detaches).
    ZeroOverlayFramebuffer,
    /// An overlay assignment carries plane ID zero.
    ZeroOverlayPlane,
    /// Overlays need a live primary plane; the CRTC is being disabled.
    OverlayWithDisabledPrimary,
    /// Only composited and direct transactions carry overlay planes.
    OverlayForUnsupportedContent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct O1PredecessorAnchor {
    pub(crate) frame_id: u64,
    pub(crate) transaction_id: OutputTransactionId,
    pub(crate) token: PageFlipToken,
    pub(crate) pool_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct O1PrepareIntent {
    pub(crate) output_generation: u64,
    pub(crate) predecessor: O1PredecessorAnchor,
    pub(crate) predicted_sequence: u64,
    pub(crate) predicted_presentation_time: MonotonicTimestampNs,
    pub(crate) render_start_deadline: MonotonicTimestampNs,
    pub(crate) refresh_interval: std::time::Duration,
    pub(crate) reason: PresentationTargetReason,
    pub(crate) clock_generation: u64,
    pub(crate) estimated: bool,
    pub(crate) predicted_unreachable: bool,
    pub(crate) selection_evidence: TargetSelectionEvidence,
}

impl O1PrepareIntent {
    pub(crate) const fn from_target(
        target: PresentationTarget,
        output_generation: u64,
        predecessor: O1PredecessorAnchor,
    ) -> Self {
        Self {
            output_generation,
            predecessor,
            predicted_sequence: target.sequence,
            predicted_presentation_time: target.presentation_time,
            render_start_deadline: target.render_start_deadline,
            refresh_interval: target.refresh_interval,
            reason: target.reason,
            clock_generation: target.clock_generation,
            estimated: target.estimated,
            predicted_unreachable: target.predicted_unreachable,
            selection_evidence: target.selection_evidence,
        }
    }

    pub(crate) const fn reason(self) -> Option<PresentationTargetReason> {
        match self.reason {
            // ReactiveDouble is advisory and cannot describe a deferred
            // reservation of a physical refresh opportunity.
            PresentationTargetReason::ReactiveDouble => None,
            reason => Some(reason),
        }
    }

    pub(crate) fn bind_target(
        self,
        claim: PrimaryRefreshClaim,
        submit_not_before: MonotonicTimestampNs,
    ) -> PresentationTarget {
        PresentationTarget {
            sequence: claim.sequence,
            presentation_time: claim.presentation_time,
            submit_not_before,
            render_start_deadline: submit_not_before,
            refresh_interval: self.refresh_interval,
            reason: self.reason,
            clock_generation: claim.clock_generation,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: claim,
            selection_evidence: TargetSelectionEvidence {
                earliest_feasible_sequence: claim.sequence,
                binding: true,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VariablePresentationReservation {
    opportunity: PresentationOpportunity,
    reason: PresentationTargetReason,
    prepared_with_overlap: bool,
    overlap_context: Option<oblivion_one::native::vrr_window::VrrOverlapContext>,
}

impl VariablePresentationReservation {
    pub(crate) const fn try_new(
        opportunity: PresentationOpportunity,
        reason: PresentationTargetReason,
    ) -> Option<Self> {
        match opportunity.timing() {
            PresentationTiming::VrrWindow { .. } => Some(Self {
                opportunity,
                reason,
                prepared_with_overlap: false,
                overlap_context: None,
            }),
            PresentationTiming::FixedVsync { .. } | PresentationTiming::AsyncImmediate { .. } => {
                None
            }
        }
    }

    pub(crate) const fn with_overlap_origin(mut self) -> Self {
        self.prepared_with_overlap = true;
        self
    }

    pub(crate) const fn with_overlap_context(mut self, context: Option<oblivion_one::native::vrr_window::VrrOverlapContext>) -> Self {
        self.overlap_context = context;
        self
    }

    pub(crate) const fn overlap_context(self) -> Option<oblivion_one::native::vrr_window::VrrOverlapContext> {
        self.overlap_context
    }

    pub(crate) const fn prepared_with_overlap(self) -> bool {
        self.prepared_with_overlap
    }

    pub(crate) const fn opportunity(self) -> PresentationOpportunity {
        self.opportunity
    }

    pub(crate) const fn timing(self) -> PresentationTiming {
        self.opportunity.timing()
    }

    pub(crate) const fn reason(self) -> PresentationTargetReason {
        self.reason
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FramePresentationReservation {
    Fixed(PresentationTarget),
    Variable(VariablePresentationReservation),
    DeferredO1(O1PrepareIntent),
    DeferredVrr(oblivion_one::native::vrr_window::VrrOverlapIntent),
}

impl FramePresentationReservation {
    pub(crate) const fn reason(self) -> Option<PresentationTargetReason> {
        match self {
            Self::Fixed(target) => Some(target.reason),
            Self::Variable(reservation) => Some(reservation.reason()),
            Self::DeferredO1(intent) => intent.reason(),
            Self::DeferredVrr(_) => None,
        }
    }

    pub(crate) const fn opportunity(self) -> Option<PresentationOpportunity> {
        match self {
            Self::Fixed(target) => Some(target.physical_opportunity()),
            Self::Variable(reservation) => Some(reservation.opportunity()),
            Self::DeferredO1(_) | Self::DeferredVrr(_) => None,
        }
    }

    pub(crate) const fn fixed_target(self) -> Option<PresentationTarget> {
        match self {
            Self::Fixed(target) => Some(target),
            Self::Variable(_) | Self::DeferredO1(_) | Self::DeferredVrr(_) => None,
        }
    }

    pub(crate) const fn variable(self) -> Option<VariablePresentationReservation> {
        match self {
            Self::Variable(reservation) => Some(reservation),
            Self::Fixed(_) | Self::DeferredO1(_) | Self::DeferredVrr(_) => None,
        }
    }

    pub(crate) const fn overlap_context(self) -> Option<oblivion_one::native::vrr_window::VrrOverlapContext> {
        match self {
            Self::Variable(reservation) => reservation.overlap_context(),
            Self::DeferredVrr(intent) => intent.context(),
            _ => None,
        }
    }

    pub(crate) const fn physical_opportunity(self) -> Option<PresentationOpportunity> {
        match self {
            Self::Fixed(target) => Some(target.physical_opportunity()),
            Self::Variable(reservation) => Some(reservation.opportunity()),
            Self::DeferredO1(_) | Self::DeferredVrr(_) => None,
        }
    }

    pub(crate) const fn physical_opportunity_id(self) -> Option<PresentationOpportunityId> {
        match self.physical_opportunity() {
            Some(opportunity) => Some(opportunity.id()),
            None => None,
        }
    }

    pub(crate) const fn is_unbound(self) -> bool {
        matches!(self, Self::DeferredO1(_) | Self::DeferredVrr(_))
    }

    pub(crate) const fn is_deferred_o1(self) -> bool {
        matches!(self, Self::DeferredO1(_))
    }
}

#[cfg(test)]
pub(crate) fn test_deferred_o1_reservation() -> FramePresentationReservation {
    let presented_at = MonotonicTimestampNs::new(0);
    let target = PresentationTarget {
        sequence: 1,
        presentation_time: presented_at,
        submit_not_before: presented_at,
        render_start_deadline: presented_at,
        refresh_interval: std::time::Duration::from_nanos(1),
        reason: PresentationTargetReason::Normal,
        clock_generation: 1,
        estimated: false,
        predicted_unreachable: false,
        physical_claim: PrimaryRefreshClaim {
            sequence: 1,
            presentation_time: presented_at,
            clock_generation: 1,
        },
        selection_evidence: TargetSelectionEvidence::default(),
    };
    let intent = O1PrepareIntent::from_target(
        target,
        1,
        O1PredecessorAnchor {
            frame_id: 1,
            transaction_id: OutputTransactionId::new(
                NonZeroU64::new(1).expect("test transaction ID is nonzero"),
            ),
            token: PageFlipToken::new(1).expect("test token is nonzero"),
            pool_generation: 1,
        },
    );
    FramePresentationReservation::DeferredO1(intent)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FramePresentationBindingError {
    NotDeferred,
    GenerationMismatch,
    ClockGenerationMismatch,
    PredecessorMismatch,
}

impl fmt::Display for OutputTransactionBuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for OutputTransactionBuildError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTransactionContent {
    Composited {
        frame_id: u64,
        render_generation: u64,
        pool_generation: u64,
        equivalent_direct_key: Option<DirectScanoutCandidateKey>,
    },
    Direct {
        frame_id: u64,
        key: DirectScanoutCandidateKey,
    },
    CompatibilityImmediate {
        frame_id: u64,
    },
    OverlayDelta {
        primary_token: PageFlipToken,
        plane_revision: PlaneStateRevision,
        refresh_frame_id: Option<u64>,
    },
    PlaneDelta {
        changed: PlaneWriteSet,
        cursor_sidecar_id: CursorSidecarId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrimaryPlaneAssignment {
    CompositorFramebuffer {
        slot: OutputSlotId,
        framebuffer_id: u32,
    },
    CompatibilityFramebuffer {
        framebuffer_id: u32,
    },
    ClientFramebuffer {
        key: DirectScanoutCandidateKey,
        framebuffer_id: u32,
    },
    Unchanged,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CursorPlaneAssignment {
    Atomic {
        desired_epoch: u64,
        state: Option<AtomicCursorVisualState>,
    },
    Unchanged,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OverlayPlaneAssignment {
    pub(crate) plane_id: u32,
    pub(crate) framebuffer_id: u32,
    /// Source rectangle and CRTC placement of the overlay.
    pub(crate) geometry: AtomicPlaneGeometry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputPlanePlan {
    primary: PrimaryPlaneAssignment,
    cursor: CursorPlaneAssignment,
    overlays: Vec<OverlayPlaneAssignment>,
    detached_overlays: Vec<u32>,
}

impl OutputPlanePlan {
    pub(crate) fn new(
        primary: PrimaryPlaneAssignment,
        cursor: CursorPlaneAssignment,
        overlays: Vec<OverlayPlaneAssignment>,
    ) -> Result<Self, OutputTransactionBuildError> {
        if !overlays.is_empty() && matches!(primary, PrimaryPlaneAssignment::Disabled) {
            return Err(OutputTransactionBuildError::OverlayWithDisabledPrimary);
        }
        for (index, overlay) in overlays.iter().enumerate() {
            if overlay.plane_id == 0 {
                return Err(OutputTransactionBuildError::ZeroOverlayPlane);
            }
            if overlay.framebuffer_id == 0 {
                return Err(OutputTransactionBuildError::ZeroOverlayFramebuffer);
            }
            if overlays[..index]
                .iter()
                .any(|earlier| earlier.plane_id == overlay.plane_id)
            {
                return Err(OutputTransactionBuildError::DuplicateOverlayPlane);
            }
        }
        Ok(Self {
            primary,
            cursor,
            overlays,
            detached_overlays: Vec::new(),
        })
    }

    pub(crate) const fn primary(&self) -> PrimaryPlaneAssignment {
        self.primary
    }

    pub(crate) const fn cursor(&self) -> &CursorPlaneAssignment {
        &self.cursor
    }

    pub(crate) fn overlays(&self) -> &[OverlayPlaneAssignment] {
        &self.overlays
    }

    pub(crate) fn detached_overlays(&self) -> &[u32] {
        &self.detached_overlays
    }

}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputAcquirePlan {
    RenderFence,
    ClientContentAlreadyReady,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputReleasePlan {
    Pageflip,
    OutFenceThenPageflip,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputSynchronizationPlan {
    acquire: OutputAcquirePlan,
    release: OutputReleasePlan,
}

impl OutputSynchronizationPlan {
    pub(crate) const fn new(acquire: OutputAcquirePlan, release: OutputReleasePlan) -> Self {
        Self { acquire, release }
    }

    pub(crate) const fn acquire(self) -> OutputAcquirePlan {
        self.acquire
    }

    pub(crate) const fn release(self) -> OutputReleasePlan {
        self.release
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputProtocolObligations {
    frame_batch_id: Option<CompositorFrameBatchId>,
    direct_surface_id: Option<u32>,
    presentation_feedback_batch_id: Option<oblivion_one::compositor::PresentationFeedbackBatchId>,
}

impl OutputProtocolObligations {
    pub(crate) const fn composited(frame_batch_id: CompositorFrameBatchId) -> Self {
        Self {
            frame_batch_id: Some(frame_batch_id),
            direct_surface_id: None,
            presentation_feedback_batch_id: None,
        }
    }

    pub(crate) const fn direct(
        frame_batch_id: CompositorFrameBatchId,
        direct_surface_id: u32,
    ) -> Self {
        Self {
            frame_batch_id: Some(frame_batch_id),
            direct_surface_id: Some(direct_surface_id),
            presentation_feedback_batch_id: None,
        }
    }

    pub(crate) const fn plane_delta() -> Self {
        Self {
            frame_batch_id: None,
            direct_surface_id: None,
            presentation_feedback_batch_id: None,
        }
    }

    pub(crate) const fn frame_batch_id(self) -> Option<CompositorFrameBatchId> {
        self.frame_batch_id
    }

    pub(crate) const fn direct_surface_id(self) -> Option<u32> {
        self.direct_surface_id
    }

    pub(crate) const fn presentation_feedback_batch_id(
        self,
    ) -> Option<oblivion_one::compositor::PresentationFeedbackBatchId> {
        self.presentation_feedback_batch_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputTransaction {
    id: OutputTransactionId,
    output_id: OutputId,
    output_generation: u64,
    created_at: MonotonicTimestampNs,
    reservation: FramePresentationReservation,
    selected_pacing_mode: NativeOutputPacingMode,
    pacing_mode: NativeOutputPacingMode,
    presentation_mode: OutputPresentationMode,
    content_type: DrmContentType,
    presentation_validation_key: Option<CompositedPresentationValidationKey>,
    content: OutputTransactionContent,
    planes: OutputPlanePlan,
    synchronization: OutputSynchronizationPlan,
    obligations: OutputProtocolObligations,
    surface_damage: Option<SurfaceDamagePresentation>,
    client_cursor_presentation_key: Option<SurfacePresentationCommitKey>,
}

impl OutputTransaction {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn composited(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        target: PresentationTarget,
        pacing_mode: NativeOutputPacingMode,
        frame_id: u64,
        render_generation: u64,
        pool_generation: u64,
        slot: OutputSlotId,
        framebuffer_id: u32,
        cursor: Option<CursorPlaneAssignment>,
        frame_batch_id: CompositorFrameBatchId,
    ) -> Result<Self, OutputTransactionBuildError> {
        Self::composited_with_direct_equivalence(
            output_id,
            id,
            output_generation,
            created_at,
            target,
            pacing_mode,
            frame_id,
            render_generation,
            pool_generation,
            slot,
            framebuffer_id,
            cursor,
            frame_batch_id,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn composited_with_direct_equivalence(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        target: PresentationTarget,
        pacing_mode: NativeOutputPacingMode,
        frame_id: u64,
        render_generation: u64,
        pool_generation: u64,
        slot: OutputSlotId,
        framebuffer_id: u32,
        cursor: Option<CursorPlaneAssignment>,
        frame_batch_id: CompositorFrameBatchId,
        equivalent_direct_key: Option<DirectScanoutCandidateKey>,
    ) -> Result<Self, OutputTransactionBuildError> {
        Self::build(
            output_id,
            id,
            output_generation,
            created_at,
            FramePresentationReservation::Fixed(target),
            pacing_mode,
            OutputTransactionContent::Composited {
                frame_id,
                render_generation,
                pool_generation,
                equivalent_direct_key,
            },
            OutputPlanePlan::new(
                PrimaryPlaneAssignment::CompositorFramebuffer {
                    slot,
                    framebuffer_id,
                },
                cursor.unwrap_or(CursorPlaneAssignment::Unchanged),
                Vec::new(),
            )?,
            OutputSynchronizationPlan::new(
                OutputAcquirePlan::RenderFence,
                OutputReleasePlan::OutFenceThenPageflip,
            ),
            OutputProtocolObligations::composited(frame_batch_id),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn composited_variable_with_direct_equivalence(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        reservation: VariablePresentationReservation,
        content_type: DrmContentType,
        pacing_mode: NativeOutputPacingMode,
        frame_id: u64,
        render_generation: u64,
        pool_generation: u64,
        slot: OutputSlotId,
        framebuffer_id: u32,
        cursor: Option<CursorPlaneAssignment>,
        frame_batch_id: CompositorFrameBatchId,
        equivalent_direct_key: Option<DirectScanoutCandidateKey>,
    ) -> Result<Self, OutputTransactionBuildError> {
        let transaction = Self::build(
            output_id,
            id,
            output_generation,
            created_at,
            FramePresentationReservation::Variable(reservation),
            pacing_mode,
            OutputTransactionContent::Composited {
                frame_id,
                render_generation,
                pool_generation,
                equivalent_direct_key,
            },
            OutputPlanePlan::new(
                PrimaryPlaneAssignment::CompositorFramebuffer {
                    slot,
                    framebuffer_id,
                },
                cursor.unwrap_or(CursorPlaneAssignment::Unchanged),
                Vec::new(),
            )?,
            OutputSynchronizationPlan::new(
                OutputAcquirePlan::RenderFence,
                OutputReleasePlan::OutFenceThenPageflip,
            ),
            OutputProtocolObligations::composited(frame_batch_id),
        )?;
        transaction.with_presentation_state(OutputPresentationMode::AdaptiveSync, content_type)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn composited_deferred_vrr(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        intent: oblivion_one::native::vrr_window::VrrOverlapIntent,
        content_type: DrmContentType,
        frame_id: u64,
        render_generation: u64,
        pool_generation: u64,
        slot: OutputSlotId,
        framebuffer_id: u32,
        cursor: Option<CursorPlaneAssignment>,
        frame_batch_id: CompositorFrameBatchId,
        equivalent_direct_key: Option<DirectScanoutCandidateKey>,
    ) -> Result<Self, OutputTransactionBuildError> {
        let predecessor = intent.predecessor();
        if predecessor.output != output_id
            || predecessor.output_generation != output_generation
            || predecessor.opportunity.clock_generation() != pool_generation
        {
            return Err(OutputTransactionBuildError::InvalidDeferredVrrIdentity);
        }
        let transaction = Self::build(
            output_id,
            id,
            output_generation,
            created_at,
            FramePresentationReservation::DeferredVrr(intent),
            NativeOutputPacingMode::ReactiveDouble,
            OutputTransactionContent::Composited {
                frame_id,
                render_generation,
                pool_generation,
                equivalent_direct_key,
            },
            OutputPlanePlan::new(
                PrimaryPlaneAssignment::CompositorFramebuffer {
                    slot,
                    framebuffer_id,
                },
                cursor.unwrap_or(CursorPlaneAssignment::Unchanged),
                Vec::new(),
            )?,
            OutputSynchronizationPlan::new(
                OutputAcquirePlan::RenderFence,
                OutputReleasePlan::OutFenceThenPageflip,
            ),
            OutputProtocolObligations::composited(frame_batch_id),
        )?;
        transaction.with_presentation_state(OutputPresentationMode::AdaptiveSync, content_type)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn direct(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        target: PresentationTarget,
        pacing_mode: NativeOutputPacingMode,
        frame_id: u64,
        key: DirectScanoutCandidateKey,
        framebuffer_id: u32,
        cursor: Option<CursorPlaneAssignment>,
        frame_batch_id: CompositorFrameBatchId,
        direct_surface_id: u32,
        release: OutputReleasePlan,
    ) -> Result<Self, OutputTransactionBuildError> {
        Self::direct_with_bound_reservation(
            output_id,
            id,
            output_generation,
            created_at,
            FramePresentationReservation::Fixed(target),
            pacing_mode,
            frame_id,
            key,
            framebuffer_id,
            cursor,
            frame_batch_id,
            direct_surface_id,
            release,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn direct_with_bound_reservation(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        reservation: FramePresentationReservation,
        pacing_mode: NativeOutputPacingMode,
        frame_id: u64,
        key: DirectScanoutCandidateKey,
        framebuffer_id: u32,
        cursor: Option<CursorPlaneAssignment>,
        frame_batch_id: CompositorFrameBatchId,
        direct_surface_id: u32,
        release: OutputReleasePlan,
    ) -> Result<Self, OutputTransactionBuildError> {
        if reservation.is_unbound() {
            return Err(OutputTransactionBuildError::UnboundDirectReservation);
        }
        Self::build(
            output_id,
            id,
            output_generation,
            created_at,
            reservation,
            pacing_mode,
            OutputTransactionContent::Direct { frame_id, key },
            OutputPlanePlan::new(
                PrimaryPlaneAssignment::ClientFramebuffer {
                    key,
                    framebuffer_id,
                },
                cursor.unwrap_or(CursorPlaneAssignment::Unchanged),
                Vec::new(),
            )?,
            OutputSynchronizationPlan::new(OutputAcquirePlan::ClientContentAlreadyReady, release),
            OutputProtocolObligations::direct(frame_batch_id, direct_surface_id),
        )
        .and_then(|transaction| {
            if reservation.variable().is_some() {
                transaction.with_presentation_state(
                    OutputPresentationMode::AdaptiveSync,
                    DrmContentType::Graphics,
                )
            } else {
                Ok(transaction)
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn composited_deferred_o1(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        intent: O1PrepareIntent,
        pacing_mode: NativeOutputPacingMode,
        frame_id: u64,
        render_generation: u64,
        pool_generation: u64,
        slot: OutputSlotId,
        framebuffer_id: u32,
        cursor: Option<CursorPlaneAssignment>,
        frame_batch_id: CompositorFrameBatchId,
    ) -> Result<Self, OutputTransactionBuildError> {
        Self::build(
            output_id,
            id,
            output_generation,
            created_at,
            FramePresentationReservation::DeferredO1(intent),
            pacing_mode,
            OutputTransactionContent::Composited {
                frame_id,
                render_generation,
                pool_generation,
                equivalent_direct_key: None,
            },
            OutputPlanePlan::new(
                PrimaryPlaneAssignment::CompositorFramebuffer {
                    slot,
                    framebuffer_id,
                },
                cursor.unwrap_or(CursorPlaneAssignment::Unchanged),
                Vec::new(),
            )?,
            OutputSynchronizationPlan::new(
                OutputAcquirePlan::RenderFence,
                OutputReleasePlan::OutFenceThenPageflip,
            ),
            OutputProtocolObligations::composited(frame_batch_id),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compatibility_composited(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        target: PresentationTarget,
        pacing_mode: NativeOutputPacingMode,
        frame_id: u64,
        render_generation: u64,
        framebuffer_id: u32,
        cursor: Option<CursorPlaneAssignment>,
        frame_batch_id: CompositorFrameBatchId,
    ) -> Result<Self, OutputTransactionBuildError> {
        Self::build(
            output_id,
            id,
            output_generation,
            created_at,
            FramePresentationReservation::Fixed(target),
            pacing_mode,
            OutputTransactionContent::Composited {
                frame_id,
                render_generation,
                pool_generation: output_generation,
                equivalent_direct_key: None,
            },
            OutputPlanePlan::new(
                PrimaryPlaneAssignment::CompatibilityFramebuffer { framebuffer_id },
                cursor.unwrap_or(CursorPlaneAssignment::Unchanged),
                Vec::new(),
            )?,
            OutputSynchronizationPlan::new(OutputAcquirePlan::None, OutputReleasePlan::Pageflip),
            OutputProtocolObligations::composited(frame_batch_id),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compatibility_immediate(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        target: PresentationTarget,
        pacing_mode: NativeOutputPacingMode,
        frame_id: u64,
        frame_batch_id: CompositorFrameBatchId,
    ) -> Result<Self, OutputTransactionBuildError> {
        Self::build(
            output_id,
            id,
            output_generation,
            created_at,
            FramePresentationReservation::Fixed(target),
            pacing_mode,
            OutputTransactionContent::CompatibilityImmediate { frame_id },
            OutputPlanePlan::new(
                PrimaryPlaneAssignment::Disabled,
                CursorPlaneAssignment::Unchanged,
                Vec::new(),
            )?,
            OutputSynchronizationPlan::new(OutputAcquirePlan::None, OutputReleasePlan::None),
            OutputProtocolObligations::composited(frame_batch_id),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cursor_plane_delta(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        target: PresentationTarget,
        pacing_mode: NativeOutputPacingMode,
        cursor_epoch: u64,
        state: Option<AtomicCursorVisualState>,
        release: OutputReleasePlan,
    ) -> Result<Self, OutputTransactionBuildError> {
        let sidecar_id =
            CursorSidecarId::new(NonZeroU64::new(cursor_epoch).expect("cursor epoch is nonzero"));
        Self::plane_delta(
            output_id,
            id,
            output_generation,
            created_at,
            target,
            pacing_mode,
            PlaneWriteSet::CURSOR,
            sidecar_id,
            cursor_epoch,
            state,
            release,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn plane_delta(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        target: PresentationTarget,
        pacing_mode: NativeOutputPacingMode,
        changed: PlaneWriteSet,
        cursor_sidecar_id: CursorSidecarId,
        cursor_epoch: u64,
        state: Option<AtomicCursorVisualState>,
        release: OutputReleasePlan,
    ) -> Result<Self, OutputTransactionBuildError> {
        Self::build(
            output_id,
            id,
            output_generation,
            created_at,
            FramePresentationReservation::Fixed(target),
            pacing_mode,
            OutputTransactionContent::PlaneDelta {
                changed,
                cursor_sidecar_id,
            },
            OutputPlanePlan::new(
                PrimaryPlaneAssignment::Unchanged,
                CursorPlaneAssignment::Atomic {
                    desired_epoch: cursor_epoch,
                    state,
                },
                Vec::new(),
            )?,
            OutputSynchronizationPlan::new(OutputAcquirePlan::None, release),
            OutputProtocolObligations::plane_delta(),
        )
    }

    /// Retirement is a visual no-op: the exact composed primary already
    /// contains the pixels beneath these overlays. No client obligations
    /// are manufactured for this maintenance transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn overlay_retirement(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        target: PresentationTarget,
        primary_token: PageFlipToken,
        plane_revision: PlaneStateRevision,
        mut planes_to_detach: Vec<u32>,
        content_type: DrmContentType,
    ) -> Result<Self, OutputTransactionBuildError> {
        planes_to_detach.sort_unstable();
        if planes_to_detach.is_empty() || planes_to_detach[0] == 0
            || planes_to_detach.windows(2).any(|pair| pair[0] == pair[1])
            || !target.is_binding()
        {
            return Err(OutputTransactionBuildError::InvalidOverlayDelta);
        }
        let mut plan = OutputPlanePlan::new(PrimaryPlaneAssignment::Unchanged,
            CursorPlaneAssignment::Unchanged, Vec::new())?;
        plan.detached_overlays = planes_to_detach;
        Self::build(output_id, id, output_generation, created_at,
            FramePresentationReservation::Fixed(target), NativeOutputPacingMode::ReactiveDouble,
            OutputTransactionContent::OverlayDelta { primary_token, plane_revision, refresh_frame_id: None },
            plan, OutputSynchronizationPlan::new(OutputAcquirePlan::None, OutputReleasePlan::Pageflip),
            OutputProtocolObligations::plane_delta())?
            .with_presentation_state(OutputPresentationMode::Vsync, content_type)
    }

    /// A content-changing overlay commit preserves the primary and cursor.
    /// Its physical scene proof is retained by the reactor until pageflip.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn overlay_refresh(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        target: PresentationTarget,
        primary_token: PageFlipToken,
        plane_revision: PlaneStateRevision,
        frame_id: u64,
        attachments: Vec<OverlayPlaneAssignment>,
        frame_batch: CompositorFrameBatchId,
        content_type: DrmContentType,
    ) -> Result<Self, OutputTransactionBuildError> {
        if !target.is_binding() || target.estimated || attachments.is_empty() || frame_id == 0 {
            return Err(OutputTransactionBuildError::InvalidOverlayDelta);
        }
        Self::build(output_id,id,output_generation,created_at,
            FramePresentationReservation::Fixed(target),NativeOutputPacingMode::ReactiveDouble,
            OutputTransactionContent::OverlayDelta { primary_token, plane_revision, refresh_frame_id: Some(frame_id) },
            OutputPlanePlan::new(PrimaryPlaneAssignment::Unchanged, CursorPlaneAssignment::Unchanged, attachments)?,
            OutputSynchronizationPlan::new(OutputAcquirePlan::None,OutputReleasePlan::Pageflip),
            OutputProtocolObligations::composited(frame_batch))?
            .with_presentation_state(OutputPresentationMode::Vsync,content_type)
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        output_id: OutputId,
        id: OutputTransactionId,
        output_generation: u64,
        created_at: MonotonicTimestampNs,
        reservation: FramePresentationReservation,
        pacing_mode: NativeOutputPacingMode,
        content: OutputTransactionContent,
        planes: OutputPlanePlan,
        synchronization: OutputSynchronizationPlan,
        obligations: OutputProtocolObligations,
    ) -> Result<Self, OutputTransactionBuildError> {
        if output_generation == 0 {
            return Err(OutputTransactionBuildError::ZeroOutputGeneration);
        }
        match content {
            OutputTransactionContent::Composited { .. } if obligations.frame_batch_id.is_none() => {
                return Err(OutputTransactionBuildError::MissingFrameBatch);
            }
            OutputTransactionContent::Direct { .. } => {
                if obligations.frame_batch_id.is_none() {
                    return Err(OutputTransactionBuildError::MissingFrameBatch);
                }
                if obligations.direct_surface_id.is_none() {
                    return Err(OutputTransactionBuildError::MissingDirectSurface);
                }
                if matches!(
                    planes.primary,
                    PrimaryPlaneAssignment::CompositorFramebuffer { .. }
                ) {
                    return Err(OutputTransactionBuildError::CompositorPrimaryForDirectContent);
                }
            }
            OutputTransactionContent::CompatibilityImmediate { .. } => {
                if obligations.frame_batch_id.is_none() {
                    return Err(OutputTransactionBuildError::MissingFrameBatch);
                }
                if obligations.direct_surface_id.is_some() {
                    return Err(OutputTransactionBuildError::DirectSurfaceForCompositedContent);
                }
                if !matches!(planes.primary, PrimaryPlaneAssignment::Disabled) {
                    return Err(OutputTransactionBuildError::DirectPrimaryForCompositedContent);
                }
            }
            OutputTransactionContent::OverlayDelta { refresh_frame_id, .. } => {
                let valid_planes = if refresh_frame_id.is_some() {
                    obligations.frame_batch_id.is_some() && !planes.overlays.is_empty() && planes.detached_overlays.is_empty()
                } else {
                    obligations.frame_batch_id.is_none() && planes.overlays.is_empty() && !planes.detached_overlays.is_empty()
                };
                if !valid_planes || obligations.direct_surface_id.is_some()
                    || !matches!(planes.primary, PrimaryPlaneAssignment::Unchanged)
                    || !matches!(planes.cursor, CursorPlaneAssignment::Unchanged)
                {
                    return Err(OutputTransactionBuildError::InvalidOverlayDelta);
                }
            }
            OutputTransactionContent::PlaneDelta { changed, .. } => {
                changed
                    .validate_cursor_delta()
                    .map_err(|_| OutputTransactionBuildError::ChangedPrimaryForPlaneDelta)?;
                if obligations.frame_batch_id.is_some() {
                    return Err(OutputTransactionBuildError::FrameBatchForPlaneDelta);
                }
                if obligations.direct_surface_id.is_some() {
                    return Err(OutputTransactionBuildError::DirectSurfaceForPlaneDelta);
                }
                if !matches!(planes.primary, PrimaryPlaneAssignment::Unchanged) {
                    return Err(OutputTransactionBuildError::ChangedPrimaryForPlaneDelta);
                }
            }
            OutputTransactionContent::Composited { .. } => {
                if obligations.direct_surface_id.is_some() {
                    return Err(OutputTransactionBuildError::DirectSurfaceForCompositedContent);
                }
                if matches!(
                    planes.primary,
                    PrimaryPlaneAssignment::ClientFramebuffer { .. }
                ) {
                    return Err(OutputTransactionBuildError::DirectPrimaryForCompositedContent);
                }
            }
        }
        Ok(Self {
            id,
            output_id,
            output_generation,
            created_at,
            reservation,
            selected_pacing_mode: pacing_mode,
            pacing_mode,
            presentation_mode: OutputPresentationMode::Vsync,
            content_type: DrmContentType::Graphics,
            presentation_validation_key: None,
            content,
            planes,
            synchronization,
            obligations,
            surface_damage: None,
            client_cursor_presentation_key: None,
        })
    }

    pub(crate) const fn id(&self) -> OutputTransactionId {
        self.id
    }

    pub(crate) const fn output_id(&self) -> OutputId {
        self.output_id
    }

    pub(crate) const fn output_generation(&self) -> u64 {
        self.output_generation
    }

    pub(crate) const fn created_at(&self) -> MonotonicTimestampNs {
        self.created_at
    }

    pub(crate) const fn reservation(&self) -> FramePresentationReservation {
        self.reservation
    }

    pub(crate) const fn fixed_target(&self) -> Option<PresentationTarget> {
        self.reservation.fixed_target()
    }

    pub(crate) fn replace_bound_target(
        &mut self,
        expected: PresentationTarget,
        replacement: PresentationTarget,
    ) -> bool {
        if self.reservation != FramePresentationReservation::Fixed(expected) {
            return false;
        }
        self.reservation = FramePresentationReservation::Fixed(replacement);
        true
    }

    pub(crate) fn bind_deferred_o1(
        &mut self,
        claim: PrimaryRefreshClaim,
        bind_at: MonotonicTimestampNs,
    ) -> Result<(), FramePresentationBindingError> {
        let FramePresentationReservation::DeferredO1(intent) = self.reservation else {
            return Err(FramePresentationBindingError::NotDeferred);
        };
        if intent.output_generation != self.output_generation {
            return Err(FramePresentationBindingError::GenerationMismatch);
        }
        if claim.clock_generation != intent.clock_generation {
            return Err(FramePresentationBindingError::ClockGenerationMismatch);
        }
        self.reservation = FramePresentationReservation::Fixed(intent.bind_target(claim, bind_at));
        Ok(())
    }

    pub(crate) fn bind_deferred_vrr(
        &mut self,
        expected: oblivion_one::native::vrr_window::VrrOverlapIntent,
        bound: VariablePresentationReservation,
    ) -> Result<(), FramePresentationBindingError> {
        if self.reservation != FramePresentationReservation::DeferredVrr(expected) {
            return Err(FramePresentationBindingError::NotDeferred);
        }
        let predecessor = expected.predecessor();
        if self.output_id != predecessor.output
            || self.output_generation != predecessor.output_generation
            || self.presentation_mode != OutputPresentationMode::AdaptiveSync
        {
            return Err(FramePresentationBindingError::GenerationMismatch);
        }
        if !bound.prepared_with_overlap() || bound.overlap_context() != expected.context() {
            return Err(FramePresentationBindingError::PredecessorMismatch);
        }
        let id = bound.opportunity().id();
        if id.clock_generation() != predecessor.opportunity.clock_generation()
            || predecessor.opportunity.sequence().checked_add(1) != Some(id.sequence())
        {
            return Err(FramePresentationBindingError::PredecessorMismatch);
        }
        self.reservation = FramePresentationReservation::Variable(bound);
        Ok(())
    }

    pub(crate) const fn pacing_mode(&self) -> NativeOutputPacingMode {
        self.pacing_mode
    }

    pub(crate) const fn presentation_mode(&self) -> OutputPresentationMode {
        self.presentation_mode
    }

    pub(crate) const fn content_type(&self) -> DrmContentType {
        self.content_type
    }

    pub(crate) const fn presentation_state_key(&self) -> OutputPresentationStateKey {
        OutputPresentationStateKey {
            mode: self.presentation_mode,
            content_type: self.content_type,
            output_generation: self.output_generation,
        }
    }

    pub(crate) fn with_presentation_state(
        mut self,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<Self, OutputTransactionBuildError> {
        if matches!(
            self.reservation,
            FramePresentationReservation::Variable(_)
                | FramePresentationReservation::DeferredVrr(_)
        ) && presentation_mode != OutputPresentationMode::AdaptiveSync
        {
            return Err(OutputTransactionBuildError::VariableRequiresAdaptiveSync);
        }
        if presentation_mode.uses_vrr()
            && matches!(
                self.reservation,
                FramePresentationReservation::DeferredO1(_)
            )
        {
            return Err(OutputTransactionBuildError::VrrCannotUseDeferredO1);
        }
        self.presentation_mode = presentation_mode;
        self.content_type = content_type;
        self.pacing_mode = if presentation_mode.is_async() || presentation_mode.uses_vrr() {
            NativeOutputPacingMode::ReactiveDouble
        } else {
            self.selected_pacing_mode
        };
        Ok(self)
    }

    pub(crate) fn with_presentation_validation_key(
        mut self,
        key: Option<CompositedPresentationValidationKey>,
    ) -> Self {
        self.presentation_validation_key = key;
        self
    }

    pub(crate) fn with_presentation_feedback_batch(
        mut self,
        batch_id: oblivion_one::compositor::PresentationFeedbackBatchId,
    ) -> Result<Self, OutputTransactionBuildError> {
        if matches!(
            self.content,
            OutputTransactionContent::CompatibilityImmediate { .. }
        ) {
            return Err(
                OutputTransactionBuildError::PresentationFeedbackBatchForCompatibilityImmediate,
            );
        }
        debug_assert!(self.obligations.presentation_feedback_batch_id.is_none());
        self.obligations.presentation_feedback_batch_id = Some(batch_id);
        Ok(self)
    }

    pub(crate) fn without_presentation_feedback_batch(mut self) -> Self {
        self.obligations.presentation_feedback_batch_id = None;
        self
    }

    pub(crate) fn with_client_cursor_presentation_key(
        mut self,
        presentation_key: Option<SurfacePresentationCommitKey>,
    ) -> Self {
        debug_assert!(self.client_cursor_presentation_key.is_none());
        self.client_cursor_presentation_key = presentation_key;
        self
    }

    pub(crate) const fn client_cursor_presentation_key(
        &self,
    ) -> Option<SurfacePresentationCommitKey> {
        self.client_cursor_presentation_key
    }

    pub(crate) fn with_surface_damage(mut self, surface_damage: SurfaceDamagePresentation) -> Self {
        debug_assert!(self.surface_damage.is_none());
        self.surface_damage = Some(surface_damage);
        self
    }

    pub(crate) fn surface_damage(&self) -> Option<&SurfaceDamagePresentation> {
        self.surface_damage.as_ref()
    }

    pub(crate) const fn presentation_validation_key(
        &self,
    ) -> Option<CompositedPresentationValidationKey> {
        self.presentation_validation_key
    }

    pub(crate) const fn content(&self) -> OutputTransactionContent {
        self.content
    }

    pub(crate) const fn direct_candidate_key(&self) -> Option<DirectScanoutCandidateKey> {
        match self.content {
            OutputTransactionContent::Direct { key, .. } => Some(key),
            OutputTransactionContent::Composited { .. }
            | OutputTransactionContent::CompatibilityImmediate { .. }
            | OutputTransactionContent::PlaneDelta { .. }
            | OutputTransactionContent::OverlayDelta { .. } => None,
        }
    }

    pub(crate) const fn equivalent_direct_key(&self) -> Option<DirectScanoutCandidateKey> {
        match self.content {
            OutputTransactionContent::Composited {
                equivalent_direct_key,
                ..
            } => equivalent_direct_key,
            OutputTransactionContent::Direct { .. }
            | OutputTransactionContent::CompatibilityImmediate { .. }
            | OutputTransactionContent::PlaneDelta { .. }
            | OutputTransactionContent::OverlayDelta { .. } => None,
        }
    }

    pub(crate) fn planes(&self) -> &OutputPlanePlan {
        &self.planes
    }

    /// Attach overlay-plane assignments to a composited or direct
    /// transaction. Other content kinds never carry overlays.
    pub(crate) fn with_overlays(
        mut self,
        overlays: Vec<OverlayPlaneAssignment>,
    ) -> Result<Self, OutputTransactionBuildError> {
        if !matches!(
            self.content,
            OutputTransactionContent::Composited { .. } | OutputTransactionContent::Direct { .. }
        ) {
            return Err(OutputTransactionBuildError::OverlayForUnsupportedContent);
        }
        self.planes = OutputPlanePlan::new(
            self.planes.primary(),
            self.planes.cursor().clone(),
            overlays,
        )?;
        Ok(self)
    }

    pub(crate) const fn synchronization(&self) -> OutputSynchronizationPlan {
        self.synchronization
    }

    pub(crate) const fn obligations(&self) -> OutputProtocolObligations {
        self.obligations
    }

    pub(crate) const fn composited_frame_identity(&self) -> Option<(u64, u64, u64)> {
        match self.content {
            OutputTransactionContent::Composited {
                frame_id,
                render_generation,
                pool_generation,
                ..
            } => Some((frame_id, render_generation, pool_generation)),
            OutputTransactionContent::Direct { .. }
            | OutputTransactionContent::CompatibilityImmediate { .. }
            | OutputTransactionContent::PlaneDelta { .. }
            | OutputTransactionContent::OverlayDelta { .. } => None,
        }
    }
}
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContentObservation {
    pub(crate) surface_id: u32,
    pub(crate) buffer_id: NonZeroU64,
    pub(crate) attachment_sequence: u64,
    pub(crate) epoch: ContentEpochId,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct ContentEpochTracker {
    current_by_surface: HashMap<u32, ContentObservation>,
    next: NonZeroU64,
}

impl Default for ContentEpochTracker {
    fn default() -> Self {
        Self {
            current_by_surface: HashMap::new(),
            next: NonZeroU64::MIN,
        }
    }
}

#[allow(dead_code)]
impl ContentEpochTracker {
    pub(crate) fn observe(
        &mut self,
        surface_id: u32,
        buffer_id: NonZeroU64,
        attachment_sequence: u64,
    ) -> ContentObservation {
        let epoch = ContentEpochId(self.next);
        self.next = epoch
            .0
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .expect("content epoch identifiers exhausted");
        let observation = ContentObservation {
            surface_id,
            buffer_id,
            attachment_sequence,
            epoch,
        };
        self.current_by_surface.insert(surface_id, observation);
        observation
    }

    pub(crate) fn record_metadata_commit(&self, surface_id: u32) -> Option<ContentEpochId> {
        self.current_by_surface
            .get(&surface_id)
            .map(|observation| observation.epoch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct OutputContentKey {
    pub(crate) surface_id: u32,
    pub(crate) buffer_id: NonZeroU64,
    pub(crate) content_epoch: ContentEpochId,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: u32,
    pub(crate) modifier: u64,
    pub(crate) transform: u32,
    pub(crate) scale_milli: u32,
    pub(crate) color_epoch: u64,
}

impl OutputContentKey {
    #[allow(clippy::too_many_arguments)]
    pub(crate) const fn new(
        surface_id: u32,
        buffer_id: NonZeroU64,
        content_epoch: ContentEpochId,
        width: u32,
        height: u32,
        format: u32,
        modifier: u64,
        transform: u32,
        scale_milli: u32,
        color_epoch: u64,
    ) -> Self {
        Self {
            surface_id,
            buffer_id,
            content_epoch,
            width,
            height,
            format,
            modifier,
            transform,
            scale_milli,
            color_epoch,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DirectScanoutCandidateKey {
    pub(crate) primary_geometry: Option<AtomicPlaneGeometry>,
    pub(crate) output_id: OutputId,
    pub(crate) content: OutputContentKey,
    pub(crate) output_generation: u64,
    pub(crate) cursor_content_key: Option<CursorContentKey>,
    pub(crate) color_epoch: u64,
}

impl DirectScanoutCandidateKey {
    pub(crate) fn from_candidate(
        candidate: &DirectScanoutSceneCandidate,
        output_id: OutputId,
        output_generation: u64,
        cursor_content_key: Option<CursorContentKey>,
        color_epoch: u64,
    ) -> Option<Self> {
        let buffer_id = NonZeroU64::new(candidate.buffer_identity.id().get())?;
        let modifier = candidate.buffer.planes().first()?.descriptor().modifier.0;
        Some(Self {
            primary_geometry: candidate.primary_geometry,
            output_id,
            content: OutputContentKey::new(
                candidate.surface_id,
                buffer_id,
                ContentEpochId::new(NonZeroU64::new(candidate.content_epoch)?),
                candidate.buffer_size.width,
                candidate.buffer_size.height,
                candidate.buffer.format().as_fourcc(),
                modifier,
                0,
                1_000,
                color_epoch,
            ),
            output_generation,
            cursor_content_key,
            color_epoch,
        })
    }
}

/// Identity for the physical KMS presentation state requested by an output
/// transaction. This deliberately remains separate from visual/content keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct OutputPresentationStateKey {
    pub(crate) mode: OutputPresentationMode,
    pub(crate) content_type: DrmContentType,
    pub(crate) output_generation: u64,
}

pub(crate) fn kms_presentation_state_is_represented(
    desired: OutputPresentationStateKey,
    confirmed: OutputPresentationStateKey,
    pending: Option<OutputPresentationStateKey>,
) -> bool {
    match pending {
        Some(pending) => pending == desired,
        None => confirmed == desired,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectPresentationStateDisposition {
    AlreadyRepresented,
    TransitionRequired,
    DeferUntilPageflip,
}

pub(crate) fn classify_direct_presentation_state(
    desired: OutputPresentationStateKey,
    confirmed: OutputPresentationStateKey,
    submitted: Option<OutputPresentationStateKey>,
) -> DirectPresentationStateDisposition {
    match submitted {
        Some(submitted) if submitted == desired => {
            DirectPresentationStateDisposition::AlreadyRepresented
        }
        Some(_) => DirectPresentationStateDisposition::DeferUntilPageflip,
        None if desired == confirmed => DirectPresentationStateDisposition::AlreadyRepresented,
        None => DirectPresentationStateDisposition::TransitionRequired,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectContentDisposition {
    NewContent,
    MatchesPresented,
    MatchesQueuedOrSubmitted,
}

pub(crate) fn classify_direct_content(
    candidate: DirectScanoutCandidateKey,
    presented: Option<DirectScanoutCandidateKey>,
    pending: Option<DirectScanoutCandidateKey>,
) -> DirectContentDisposition {
    if presented == Some(candidate) {
        // A confirmed presented assignment is authoritative when it overlaps
        // with a pending snapshot.
        DirectContentDisposition::MatchesPresented
    } else if pending == Some(candidate) {
        DirectContentDisposition::MatchesQueuedOrSubmitted
    } else {
        DirectContentDisposition::NewContent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::presentation::ledger::{
        OutputTransactionError, OutputTransactionLedger,
    };
    use oblivion_one::native::buffering::{PresentationOpportunity, PresentationOpportunityId};
    use oblivion_one::native::presentation_timing::PresentationTiming;
    use std::time::Duration;

    fn target() -> PresentationTarget {
        let presentation_time = MonotonicTimestampNs::new(12_121_212);
        PresentationTarget {
            sequence: 2,
            presentation_time,
            submit_not_before: MonotonicTimestampNs::new(11_621_212),
            render_start_deadline: MonotonicTimestampNs::new(11_621_212),
            refresh_interval: Duration::from_nanos(6_060_606),
            reason: PresentationTargetReason::PredictedPressure,
            clock_generation: 3,
            estimated: true,
            predicted_unreachable: false,
            physical_claim: PrimaryRefreshClaim {
                sequence: 2,
                presentation_time,
                clock_generation: 3,
            },
            selection_evidence: TargetSelectionEvidence::default(),
        }
    }

    fn vrr_opportunity() -> PresentationOpportunity {
        PresentationOpportunity::new(
            PresentationOpportunityId::new(5, 12),
            PresentationTiming::VrrWindow {
                anchor: MonotonicTimestampNs::new(1_000_000_000),
                earliest_present: MonotonicTimestampNs::new(1_006_000_000),
                presentation_not_before: Some(MonotonicTimestampNs::new(1_010_333_333)),
                preferred_present: MonotonicTimestampNs::new(1_010_333_333),
                service_deadline: None,
                shortest_interval: Duration::from_millis(6),
                longest_interval: Some(Duration::from_millis(20)),
            },
        )
    }

    #[test]
    fn variable_reservation_rejects_non_vrr_opportunities() {
        let id = PresentationOpportunityId::new(5, 12);

        assert_eq!(
            VariablePresentationReservation::try_new(
                PresentationOpportunity::fixed_vsync(
                    id,
                    MonotonicTimestampNs::new(1_006_000_000),
                    Duration::from_millis(6),
                ),
                PresentationTargetReason::CommitTiming,
            ),
            None
        );
        assert_eq!(
            VariablePresentationReservation::try_new(
                PresentationOpportunity::new(
                    id,
                    PresentationTiming::AsyncImmediate {
                        not_before: MonotonicTimestampNs::new(1_010_333_333),
                    },
                ),
                PresentationTargetReason::CommitTiming,
            ),
            None
        );
    }

    #[test]
    fn variable_reservation_preserves_opportunity_identity_and_timing() {
        let opportunity = vrr_opportunity();
        let timing = opportunity.timing();
        let reservation = VariablePresentationReservation::try_new(
            opportunity,
            PresentationTargetReason::CommitTiming,
        )
        .expect("VRR opportunity is accepted");

        assert_eq!(reservation.opportunity(), opportunity);
        assert_eq!(
            reservation.opportunity().id(),
            PresentationOpportunityId::new(5, 12)
        );
        assert_eq!(reservation.timing(), timing);
        assert_eq!(reservation.reason(), PresentationTargetReason::CommitTiming);
        let updated_opportunity = PresentationOpportunity::new(
            opportunity.id(),
            PresentationTiming::VrrWindow {
                anchor: MonotonicTimestampNs::new(1_000_000_000),
                earliest_present: MonotonicTimestampNs::new(1_006_000_000),
                presentation_not_before: Some(MonotonicTimestampNs::new(1_011_000_000)),
                preferred_present: MonotonicTimestampNs::new(1_011_000_000),
                service_deadline: None,
                shortest_interval: Duration::from_millis(6),
                longest_interval: Some(Duration::from_millis(20)),
            },
        );
        assert_ne!(updated_opportunity.timing(), reservation.timing());
        assert_eq!(reservation.timing(), timing);

        let variable = FramePresentationReservation::Variable(reservation);
        assert_eq!(variable.fixed_target(), None);
        assert_eq!(variable.physical_opportunity(), Some(opportunity));
    }

    #[test]
    fn fixed_reservation_keeps_its_target_and_physical_opportunity() {
        let target = target();
        let reservation = FramePresentationReservation::Fixed(target);

        assert_eq!(reservation.fixed_target(), Some(target));
        assert_eq!(
            reservation.physical_opportunity(),
            Some(target.physical_opportunity())
        );
    }

    #[test]
    fn reservation_metadata_distinguishes_variable_from_deferred_o1() {
        let target = target();
        let fixed = FramePresentationReservation::Fixed(target);
        let variable_reservation = VariablePresentationReservation::try_new(
            vrr_opportunity(),
            PresentationTargetReason::CommitTiming,
        )
        .expect("VRR opportunity is accepted");
        let variable = FramePresentationReservation::Variable(variable_reservation);
        let deferred = FramePresentationReservation::DeferredO1(O1PrepareIntent::from_target(
            target,
            7,
            O1PredecessorAnchor {
                frame_id: 11,
                transaction_id: OutputTransactionId::new(
                    NonZeroU64::new(12).expect("test transaction ID"),
                ),
                token: PageFlipToken::new(13).expect("test pageflip token"),
                pool_generation: 7,
            },
        ));

        assert_eq!(
            fixed.reason(),
            Some(PresentationTargetReason::PredictedPressure)
        );
        assert_eq!(fixed.opportunity(), Some(target.physical_opportunity()));
        assert_eq!(fixed.fixed_target(), Some(target));
        assert_eq!(fixed.variable(), None);
        assert!(!fixed.is_deferred_o1());

        assert_eq!(
            variable.reason(),
            Some(PresentationTargetReason::CommitTiming)
        );
        assert_eq!(variable.opportunity(), Some(vrr_opportunity()));
        assert_eq!(variable.fixed_target(), None);
        assert_eq!(variable.variable(), Some(variable_reservation));
        assert!(!variable.is_deferred_o1());

        assert_eq!(
            deferred.reason(),
            Some(PresentationTargetReason::PredictedPressure)
        );
        assert_eq!(deferred.opportunity(), None);
        assert_eq!(deferred.fixed_target(), None);
        assert_eq!(deferred.variable(), None);
        assert!(deferred.is_deferred_o1());

        let mut advisory_target = target;
        advisory_target.reason = PresentationTargetReason::ReactiveDouble;
        let advisory_deferred =
            FramePresentationReservation::DeferredO1(O1PrepareIntent::from_target(
                advisory_target,
                7,
                O1PredecessorAnchor {
                    frame_id: 11,
                    transaction_id: OutputTransactionId::new(
                        NonZeroU64::new(12).expect("test transaction ID"),
                    ),
                    token: PageFlipToken::new(13).expect("test pageflip token"),
                    pool_generation: 7,
                },
            ));
        assert_eq!(advisory_deferred.reason(), None);
        assert!(advisory_deferred.is_deferred_o1());
    }

    #[test]
    fn deferred_o1_binding_creates_exact_claim_once() {
        let intent = O1PrepareIntent::from_target(
            target(),
            7,
            O1PredecessorAnchor {
                frame_id: 11,
                transaction_id: OutputTransactionId::new(
                    NonZeroU64::new(12).expect("test transaction ID"),
                ),
                token: PageFlipToken::new(13).expect("test pageflip token"),
                pool_generation: 7,
            },
        );
        let id = OutputTransactionId::new(NonZeroU64::new(14).expect("test transaction ID"));
        let frame_batch_id =
            CompositorFrameBatchId::new(NonZeroU64::new(15).expect("test frame batch ID"));
        let mut transaction = OutputTransaction::composited_deferred_o1(
            OutputId::from_raw(1).expect("test output id"),
            id,
            7,
            MonotonicTimestampNs::new(1),
            intent,
            NativeOutputPacingMode::PredictiveTriple,
            16,
            1,
            7,
            OutputSlotId::new(1).expect("test output slot"),
            42,
            None,
            frame_batch_id,
        )
        .expect("deferred transaction");
        assert!(transaction.fixed_target().is_none());
        assert_eq!(transaction.reservation().physical_opportunity(), None);
        assert_eq!(
            transaction
                .clone()
                .with_presentation_state(
                    OutputPresentationMode::AdaptiveSync,
                    DrmContentType::Graphics,
                )
                .unwrap_err(),
            OutputTransactionBuildError::VrrCannotUseDeferredO1
        );
        let mut ledger = OutputTransactionLedger::new_for_output(transaction.output_id());
        ledger
            .insert(transaction.clone())
            .expect("deferred transaction enters the ledger");
        assert_eq!(
            ledger.replace_presentation_state_before_submit(
                id,
                OutputPresentationMode::AdaptiveSync,
                DrmContentType::Graphics,
                None,
            ),
            Err(OutputTransactionError::VrrCannotUseDeferredO1)
        );
        assert_eq!(
            ledger
                .transaction(id)
                .expect("deferred transaction remains active")
                .descriptor()
                .presentation_mode(),
            OutputPresentationMode::Vsync,
            "rejected replacement leaves the deferred transaction unchanged"
        );

        let claim = PrimaryRefreshClaim {
            sequence: 3,
            presentation_time: MonotonicTimestampNs::new(18_181_818),
            clock_generation: 3,
        };
        transaction
            .bind_deferred_o1(claim, MonotonicTimestampNs::new(17_681_818))
            .expect("deferred transaction binds");
        assert_eq!(transaction.fixed_target().unwrap().physical_claim(), claim);
        assert_eq!(
            transaction
                .bind_deferred_o1(claim, MonotonicTimestampNs::new(17_681_818))
                .unwrap_err(),
            FramePresentationBindingError::NotDeferred
        );
    }

    #[test]
    fn only_non_vsync_modes_override_and_then_restore_selected_pacing() {
        let frame_batch_id =
            CompositorFrameBatchId::new(NonZeroU64::new(15).expect("test frame batch ID"));
        let base = OutputTransaction::compatibility_composited(
            OutputId::from_raw(1).expect("test output id"),
            OutputTransactionId::new(NonZeroU64::new(14).expect("test transaction ID")),
            7,
            MonotonicTimestampNs::new(1),
            target(),
            NativeOutputPacingMode::PredictiveTriple,
            16,
            1,
            88,
            None,
            frame_batch_id,
        )
        .expect("compatibility transaction");
        assert_eq!(
            base.reservation(),
            FramePresentationReservation::Fixed(target())
        );
        assert_eq!(base.reservation().fixed_target(), Some(target()));
        assert_eq!(
            base.reservation().physical_opportunity(),
            Some(target().physical_opportunity())
        );

        for mode in [
            OutputPresentationMode::AdaptiveSync,
            OutputPresentationMode::Async,
            OutputPresentationMode::AdaptiveAsync,
        ] {
            assert_eq!(
                base.clone()
                    .with_presentation_state(mode, DrmContentType::Graphics)
                    .expect("VRR compatibility transaction is not deferred O1")
                    .pacing_mode(),
                NativeOutputPacingMode::ReactiveDouble
            );
        }
        assert_eq!(
            base.clone()
                .with_presentation_state(
                    OutputPresentationMode::AdaptiveSync,
                    DrmContentType::Graphics,
                )
                .expect("VRR compatibility transaction is not deferred O1")
                .with_presentation_state(OutputPresentationMode::Vsync, DrmContentType::Graphics)
                .expect("Vsync compatibility state is valid")
                .pacing_mode(),
            NativeOutputPacingMode::PredictiveTriple
        );
        assert_eq!(
            base.with_presentation_state(OutputPresentationMode::Vsync, DrmContentType::Graphics)
                .expect("Vsync compatibility state is valid")
                .pacing_mode(),
            NativeOutputPacingMode::PredictiveTriple
        );
    }

    #[test]
    fn variable_composited_transaction_requires_adaptive_sync_and_keeps_reactive_pacing() {
        let frame_batch_id =
            CompositorFrameBatchId::new(NonZeroU64::new(19).expect("test frame batch ID"));
        let reservation = VariablePresentationReservation::try_new(
            vrr_opportunity(),
            PresentationTargetReason::ReactiveDouble,
        )
        .expect("test VRR opportunity");
        let transaction = OutputTransaction::composited_variable_with_direct_equivalence(
            OutputId::from_raw(1).expect("test output ID"),
            OutputTransactionId::new(NonZeroU64::new(20).expect("test transaction ID")),
            7,
            MonotonicTimestampNs::new(1),
            reservation,
            DrmContentType::Graphics,
            NativeOutputPacingMode::ReactiveDouble,
            21,
            22,
            7,
            OutputSlotId::new(0).expect("test output slot"),
            23,
            None,
            frame_batch_id,
            None,
        )
        .expect("variable composited transaction");

        assert_eq!(
            transaction.reservation(),
            FramePresentationReservation::Variable(reservation)
        );
        assert_eq!(
            transaction
                .clone()
                .with_presentation_state(
                    OutputPresentationMode::AdaptiveSync,
                    DrmContentType::Graphics,
                )
                .expect("Variable AdaptiveSync is valid")
                .pacing_mode(),
            NativeOutputPacingMode::ReactiveDouble
        );
        assert_eq!(
            transaction
                .clone()
                .with_presentation_state(OutputPresentationMode::Vsync, DrmContentType::Graphics)
                .expect_err("Variable reservation cannot change domains"),
            OutputTransactionBuildError::VariableRequiresAdaptiveSync
        );
        assert_eq!(
            transaction.reservation(),
            FramePresentationReservation::Variable(reservation),
            "a rejected fixed-mode fallback must leave the same physical owner Variable"
        );
    }

    #[test]
    fn direct_scanout_transaction_keeps_its_fixed_phase_one_reservation() {
        let output_id = OutputId::from_raw(1).expect("test output ID");
        let key = DirectScanoutCandidateKey {
            primary_geometry: None,
            output_id,
            content: OutputContentKey::new(
                7,
                NonZeroU64::new(8).expect("test buffer ID"),
                ContentEpochId::new(NonZeroU64::new(9).expect("test content epoch")),
                1920,
                1080,
                0x3432_5258,
                0,
                0,
                1_000,
                0,
            ),
            output_generation: 7,
            cursor_content_key: None,
            color_epoch: 0,
        };
        let mut direct_target = target();
        direct_target.clock_generation = 7;
        direct_target.physical_claim.clock_generation = 7;
        let transaction = OutputTransaction::direct(
            output_id,
            OutputTransactionId::new(NonZeroU64::new(30).expect("test transaction ID")),
            7,
            MonotonicTimestampNs::new(1),
            direct_target,
            NativeOutputPacingMode::ReactiveDouble,
            31,
            key,
            32,
            None,
            CompositorFrameBatchId::new(NonZeroU64::new(33).expect("test frame batch ID")),
            7,
            OutputReleasePlan::Pageflip,
        )
        .expect("Direct transaction remains valid");

        assert_eq!(
            transaction.reservation(),
            FramePresentationReservation::Fixed(direct_target)
        );
        assert!(transaction.reservation().variable().is_none());
        let variable = VariablePresentationReservation::try_new(
            vrr_opportunity(),
            PresentationTargetReason::ReactiveDouble,
        )
        .unwrap();
        let build = |reservation| {
            OutputTransaction::direct_with_bound_reservation(
                output_id,
                OutputTransactionId::new(NonZeroU64::new(34).unwrap()),
                7,
                MonotonicTimestampNs::new(1),
                reservation,
                NativeOutputPacingMode::PredictiveTriple,
                35,
                key,
                32,
                None,
                CompositorFrameBatchId::new(NonZeroU64::new(36).unwrap()),
                7,
                OutputReleasePlan::Pageflip,
            )
        };
        let adaptive = build(FramePresentationReservation::Variable(variable)).unwrap();
        assert_eq!(
            adaptive.reservation(),
            FramePresentationReservation::Variable(variable)
        );
        assert_eq!(
            adaptive.presentation_mode(),
            OutputPresentationMode::AdaptiveSync
        );
        assert_eq!(
            adaptive.pacing_mode(),
            NativeOutputPacingMode::ReactiveDouble
        );
        assert_eq!(
            adaptive
                .clone()
                .with_presentation_state(OutputPresentationMode::Vsync, DrmContentType::Graphics)
                .unwrap_err(),
            OutputTransactionBuildError::VariableRequiresAdaptiveSync
        );
        assert_eq!(
            build(test_deferred_o1_reservation()).unwrap_err(),
            OutputTransactionBuildError::UnboundDirectReservation
        );

        let with_overlay = transaction
            .with_overlays(vec![overlay(8, 70)])
            .expect("direct transactions carry overlays");
        assert_eq!(with_overlay.planes().overlays(), &[overlay(8, 70)]);
        assert!(matches!(
            with_overlay.planes().primary(),
            PrimaryPlaneAssignment::ClientFramebuffer { .. }
        ));
    }

    fn overlay(plane_id: u32, framebuffer_id: u32) -> OverlayPlaneAssignment {
        OverlayPlaneAssignment {
            plane_id,
            framebuffer_id,
            geometry: AtomicPlaneGeometry::fullscreen(640, 360).expect("test overlay geometry"),
        }
    }

    fn composited_plan(
        overlays: Vec<OverlayPlaneAssignment>,
    ) -> Result<OutputPlanePlan, OutputTransactionBuildError> {
        OutputPlanePlan::new(
            PrimaryPlaneAssignment::CompatibilityFramebuffer { framebuffer_id: 5 },
            CursorPlaneAssignment::Unchanged,
            overlays,
        )
    }

    #[test]
    fn plane_plan_accepts_distinct_overlays_and_keeps_their_order() {
        let plan = composited_plan(vec![overlay(8, 70), overlay(12, 71)]).expect("valid overlays");
        let planes: Vec<u32> = plan.overlays().iter().map(|o| o.plane_id).collect();
        assert_eq!(planes, vec![8, 12]);
        assert!(
            composited_plan(Vec::new())
                .expect("no overlays")
                .overlays()
                .is_empty()
        );
    }

    #[test]
    fn plane_plan_rejects_invalid_overlay_assignments() {
        assert_eq!(
            composited_plan(vec![overlay(8, 70), overlay(8, 71)]).unwrap_err(),
            OutputTransactionBuildError::DuplicateOverlayPlane
        );
        assert_eq!(
            composited_plan(vec![overlay(8, 0)]).unwrap_err(),
            OutputTransactionBuildError::ZeroOverlayFramebuffer
        );
        assert_eq!(
            composited_plan(vec![overlay(0, 70)]).unwrap_err(),
            OutputTransactionBuildError::ZeroOverlayPlane
        );
        assert_eq!(
            OutputPlanePlan::new(
                PrimaryPlaneAssignment::Disabled,
                CursorPlaneAssignment::Unchanged,
                vec![overlay(8, 70)],
            )
            .unwrap_err(),
            OutputTransactionBuildError::OverlayWithDisabledPrimary
        );
    }

    #[test]
    fn only_composited_and_direct_transactions_carry_overlays() {
        let immediate = OutputTransaction::compatibility_immediate(
            OutputId::from_raw(1).expect("test output id"),
            OutputTransactionId::new(NonZeroU64::new(14).expect("test transaction ID")),
            7,
            MonotonicTimestampNs::new(1),
            target(),
            NativeOutputPacingMode::PredictiveTriple,
            16,
            CompositorFrameBatchId::new(NonZeroU64::new(15).expect("test frame batch ID")),
        )
        .expect("compatibility immediate transaction");
        assert_eq!(
            immediate.with_overlays(vec![overlay(8, 70)]).unwrap_err(),
            OutputTransactionBuildError::OverlayForUnsupportedContent
        );
    }
}
