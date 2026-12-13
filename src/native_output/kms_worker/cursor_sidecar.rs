#![allow(dead_code)]

use std::sync::Arc;

use crate::native_output::{
    CursorFramebufferPin, CursorPlaneAssignment, OutputTransaction, OutputTransactionId,
    presentation::cursor_trace::CursorRevealTraceSnapshot,
    presentation::plane::{CursorRevision, CursorSidecarId, PresentedCursorDelivery},
    presentation::plane_policy::CursorCapabilityKey,
};
use oblivion_one::native::presentation_deadline::{MonotonicTimestampNs, PresentationTarget};

use super::KmsTestOnlyPolicy;
use super::KmsValidationBase;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorSidecarCoupling {
    Independent,
    MustBundleWith(OutputTransactionId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorSidecarReturnReason {
    RequiredPrimaryPassedFreeze,
    RequiredPrimaryTerminal,
    GenerationInvalidated,
    Quiesced,
}

#[derive(Debug, Clone)]
pub(crate) struct CursorSidecar {
    pub(crate) id: CursorSidecarId,
    pub(crate) transaction: Arc<OutputTransaction>,
    pub(crate) revision: CursorRevision,
    pub(crate) assignment: CursorPlaneAssignment,
    pub(crate) lease: Option<CursorFramebufferPin>,
    pub(crate) coupling: CursorSidecarCoupling,
    pub(crate) created_at: MonotonicTimestampNs,
    pub(crate) deadline: PresentationTarget,
    pub(crate) crtc_id: u32,
    pub(crate) test_policy: KmsTestOnlyPolicy,
    pub(crate) cursor_delivery: PresentedCursorDelivery,
    pub(crate) capability_key: Option<CursorCapabilityKey>,
    pub(crate) trace_reveal: Option<CursorRevealTraceSnapshot>,
    pub(crate) validation_base: KmsValidationBase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CursorFusionBlocker {
    Domain,
    Reservation,
    ValidationBase,
    PresentationState,
    Coverage,
    Coupling,
    ColorBarrier,
    SoftwareCursor,
    ResourceConflict,
    StaleRevision,
    Payload,
    DeadlineBudget,
    DriverCooldown,
}

impl CursorFusionBlocker {
    pub(super) const COUNT: usize = 13;
    pub(super) const ALL: [Self; Self::COUNT] = [
        Self::Domain, Self::Reservation, Self::ValidationBase, Self::PresentationState,
        Self::Coverage, Self::Coupling, Self::ColorBarrier, Self::SoftwareCursor,
        Self::ResourceConflict, Self::StaleRevision, Self::Payload, Self::DeadlineBudget, Self::DriverCooldown,
    ];
    pub(super) const fn metric_name(self) -> &'static str {
        match self {
            Self::Domain => "cursor_fusion_blocked_domain",
            Self::Reservation => "cursor_fusion_blocked_reservation",
            Self::ValidationBase => "cursor_fusion_blocked_validation_base",
            Self::PresentationState => "cursor_fusion_blocked_presentation",
            Self::Coverage => "cursor_fusion_blocked_coverage",
            Self::Coupling => "cursor_fusion_blocked_coupling",
            Self::ColorBarrier => "cursor_fusion_blocked_color",
            Self::SoftwareCursor => "cursor_fusion_blocked_software_cursor",
            Self::ResourceConflict => "cursor_fusion_blocked_resource",
            Self::StaleRevision => "cursor_fusion_blocked_revision",
            Self::Payload => "cursor_fusion_blocked_payload",
            Self::DeadlineBudget => "cursor_fusion_blocked_deadline_budget",
            Self::DriverCooldown => "cursor_fusion_blocked_driver_cooldown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CursorFusionPlan {
    Add,
    Replace,
}

impl CursorSidecar {
    pub(crate) fn can_fuse_with(&self, job: &super::KmsCommitJob) -> bool {
        let dependencies = super::dependency::CommitDependencies::from_job(job);
        self.plan_fusion(job, dependencies.as_ref()).is_ok()
    }

    /// Decide before transferring any lease. No partial merge on rejection;
    /// coupled work stays in its exact transaction domain.
    pub(super) fn plan_fusion(
        &self,
        job: &super::KmsCommitJob,
        dependencies: Option<&super::dependency::CommitDependencies>,
    ) -> Result<CursorFusionPlan, CursorFusionBlocker> {
        use crate::native_output::{OutputTransactionContent, PrimaryPlaneAssignment};
        use CursorFusionBlocker::*;
        if self.transaction.output_id() != job.output_id
            || self.transaction.output_generation() != job.output_epoch.get()
            || self.crtc_id != job.crtc_id
        { return Err(Domain); }
        if self.transaction.reservation() != job.reservation
            || job.fixed_target() != Some(self.deadline)
        { return Err(Reservation); }
        if self.validation_base != job.validation_base { return Err(ValidationBase); }
        if self.transaction.presentation_mode() != job.presentation_mode()
            || self.transaction.content_type() != job.content_type()
            || job.presentation_mode().is_async()
        { return Err(PresentationState); }
        if !job.primary_coverage.is_complete() { return Err(Coverage); }
        if matches!(job.kind, crate::native_output::runtime::AtomicCommitKind::OverlayDelta { .. })
            && (self.coupling != CursorSidecarCoupling::Independent
                || self.cursor_delivery != job.cursor_delivery
                || self.cursor_delivery == PresentedCursorDelivery::Software
                || job.owners.cursor().is_some())
        { return Err(Coupling); }
        if matches!(job.kind, crate::native_output::runtime::AtomicCommitKind::OverlayDelta { .. }) {
            let KmsValidationBase::Presented { snapshot, .. } = job.validation_base else { return Err(ValidationBase); };
            if !self.revision.strictly_newer_than(snapshot.cursor.revision) { return Err(StaleRevision); }
            if self.assignment != *self.transaction.planes().cursor()
                || !matches!(&self.assignment,
                    CursorPlaneAssignment::Atomic { state: None, .. } if self.lease.is_none()
                        && self.cursor_delivery == PresentedCursorDelivery::Hidden)
                    && !matches!(&self.assignment,
                        CursorPlaneAssignment::Atomic { state: Some(state), .. } if state.visible
                            && self.cursor_delivery == PresentedCursorDelivery::Hardware
                            && self.lease.as_ref().is_some_and(|pin|
                                Some(pin.framebuffer_id().get()) == state.framebuffer_id
                                && pin.matches_image_generation(state.image_generation)))
            { return Err(Payload); }
        }
        if let CursorSidecarCoupling::MustBundleWith(required) = self.coupling
            && job.owners.primary_transaction_id() != Some(required)
        { return Err(Coupling); }
        // Color updates are globally qualified. Required coupled cursor work
        // can still participate in the exact combined TEST_ONLY contract.
        if job.owners.color().is_some() && self.coupling == CursorSidecarCoupling::Independent {
            return Err(ColorBarrier);
        }
        if !matches!(self.transaction.content(), OutputTransactionContent::PlaneDelta { .. })
            || !matches!(self.transaction.planes().primary(), PrimaryPlaneAssignment::Unchanged)
            || matches!(self.assignment, CursorPlaneAssignment::Unchanged)
        { return Err(Payload); }
        if matches!(
            job.primary_cursor_presentation,
            super::KmsPrimaryCursorPresentation::Promote(state)
                if state.delivery == PresentedCursorDelivery::Software
        ) && matches!(self.assignment, CursorPlaneAssignment::Atomic { state: Some(ref state), .. } if state.visible)
        { return Err(SoftwareCursor); }

        let framebuffer = match &self.assignment {
            CursorPlaneAssignment::Atomic { state: Some(state), .. } => state.framebuffer_id,
            _ => None,
        };
        let source = self.lease.as_ref().and_then(|pin| pin.client_source_identity());
        let fence = self.lease.as_ref().and_then(|pin| pin.acquire_fence())
            .map(|fd| std::os::fd::AsRawFd::as_raw_fd(&fd));
        let replace = !matches!(job.cursor, super::KmsCursorUpdate::Unchanged);
        let Some(dependencies) = dependencies else { return Err(Payload); };
        if dependencies.cursor_conflict(framebuffer, source, fence, replace).is_some() {
            return Err(ResourceConflict);
        }
        if job.owners.cursor().is_some_and(|owner| !self.revision.strictly_newer_than(owner.revision)) {
            return Err(StaleRevision);
        }
        Ok(if replace { CursorFusionPlan::Replace } else { CursorFusionPlan::Add })
    }

    fn same_output_lifetime(&self, incoming: &Self) -> bool {
        self.transaction.output_id() == incoming.transaction.output_id()
            && self.transaction.output_generation() == incoming.transaction.output_generation()
            && self.crtc_id == incoming.crtc_id
    }

    fn same_coalescing_domain(&self, incoming: &Self) -> bool {
        self.same_output_lifetime(incoming)
            && self.deadline == incoming.deadline
            && self.transaction.reservation() == incoming.transaction.reservation()
            && self.validation_base == incoming.validation_base
            && self.coupling == incoming.coupling
            && self.transaction.presentation_state_key() == incoming.transaction.presentation_state_key()
    }

    pub(crate) fn supersedes(&self, incoming: &Self) -> bool {
        self.same_coalescing_domain(incoming)
            && self.revision.strictly_newer_than(incoming.revision)
    }

    /// Admission selects exactly one immutable owner. Never synthesize
    /// a combined revision out of incomparable image/motion/visibility
    /// epochs. An obsolete sample cannot become fresh by changing target.
    pub(super) fn coalescing_decision(&self, incoming: &Self) -> SidecarCoalescingDecision {
        use SidecarCoalescingDecision::*;
        if !self.same_output_lifetime(incoming) {
            return ReplaceDomain;
        }
        if self.revision != incoming.revision && !incoming.revision.strictly_newer_than(self.revision) {
            return PreserveRevision;
        }
        if !self.same_coalescing_domain(incoming) {
            return ReplaceDomain;
        }
        // Same revision is not sufficient evidence of equivalence. A
        // fresh lease may carry a producer dependency, and an incoming
        // transaction can have its own client obligations. Keep those on
        // the regular lossless replacement/settlement path.
        if self.revision == incoming.revision
            && self.assignment == incoming.assignment
            && self.cursor_delivery == incoming.cursor_delivery
            && self.capability_key == incoming.capability_key
            && self.test_policy == incoming.test_policy
            && self.lease.is_none() && incoming.lease.is_none()
            && self.trace_reveal.is_none() && incoming.trace_reveal.is_none()
            && incoming.transaction.client_cursor_presentation_key().is_none()
            && incoming.transaction.obligations().presentation_feedback_batch_id().is_none()
            && incoming.transaction.obligations().frame_batch_id().is_none()
        {
            return PreserveDuplicate;
        }
        ReplaceCompatible
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SidecarCoalescingDecision {
    PreserveRevision,
    PreserveDuplicate,
    ReplaceCompatible,
    ReplaceDomain,
}

#[derive(Debug, Default)]
pub(crate) struct CursorSidecarMailbox {
    pending: Option<CursorSidecar>,
}

impl CursorSidecarMailbox {
    pub(crate) fn offer(&mut self, sidecar: CursorSidecar) -> Option<CursorSidecar> {
        let replaced = self.pending.replace(sidecar);
        crate::pointer_debug::cursor_presentation_log_lazy(|| {
            let incoming = self.pending.as_ref().expect("sidecar was inserted");
            format!(
                "event=cursor_sidecar_replacement incoming_id={} incoming_transaction_id={} incoming_revision={:?} incoming_delivery={:?} incoming_assignment={:?} replaced={:?}",
                incoming.id.get(),
                incoming.transaction.id().get(),
                incoming.revision,
                incoming.cursor_delivery,
                &incoming.assignment,
                replaced.as_ref().map(|sidecar| (
                    sidecar.id.get(),
                    sidecar.transaction.id().get(),
                    sidecar.revision,
                    sidecar.cursor_delivery,
                    &sidecar.assignment,
                ))
            )
        });
        replaced
    }

    pub(crate) fn pending(&self) -> Option<&CursorSidecar> {
        self.pending.as_ref()
    }

    pub(crate) fn take(&mut self) -> Option<CursorSidecar> {
        self.pending.take()
    }

    pub(crate) fn take_must_bundle_with(
        &mut self,
        transaction_id: OutputTransactionId,
    ) -> Option<CursorSidecar> {
        self.pending
            .as_ref()
            .is_some_and(|sidecar| {
                sidecar.coupling == CursorSidecarCoupling::MustBundleWith(transaction_id)
            })
            .then(|| self.pending.take())
            .flatten()
    }

    pub(crate) fn take_independent_due(
        &mut self,
        output_id: oblivion_one::core::OutputId,
        output_generation: u64,
        crtc_id: u32,
        target: PresentationTarget,
    ) -> Option<CursorSidecar> {
        let promotable = self.pending.as_ref().is_some_and(|sidecar| {
            sidecar.transaction.output_id() == output_id
                && sidecar.transaction.output_generation() == output_generation
                && sidecar.crtc_id == crtc_id
                && sidecar.deadline.clock_generation == target.clock_generation
                && sidecar.deadline.presentation_time.get() <= target.presentation_time.get()
                && matches!(sidecar.coupling, CursorSidecarCoupling::Independent)
        });
        promotable.then(|| self.pending.take()).flatten()
    }

    pub(crate) fn claim_for(
        &mut self,
        output_id: oblivion_one::core::OutputId,
        output_generation: u64,
        crtc_id: u32,
        target: PresentationTarget,
        primary_transaction_id: Option<OutputTransactionId>,
    ) -> Option<CursorSidecar> {
        let eligible = self.pending.as_ref().is_some_and(|sidecar| {
            sidecar.transaction.output_id() == output_id
                && sidecar.transaction.output_generation() == output_generation
                && sidecar.crtc_id == crtc_id
                && sidecar.deadline == target
                && match sidecar.coupling {
                    CursorSidecarCoupling::Independent => true,
                    CursorSidecarCoupling::MustBundleWith(required) => {
                        primary_transaction_id == Some(required)
                    }
                }
        });
        eligible.then(|| self.pending.take()).flatten()
    }

    pub(crate) fn len(&self) -> usize {
        usize::from(self.pending.is_some())
    }
}
