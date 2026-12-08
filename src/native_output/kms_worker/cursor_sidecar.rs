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

impl CursorSidecar {
    /// The primary owns the CRTC-wide properties. A sidecar may only add
    /// a disjoint cursor-plane write, never silently change those properties
    /// or draw a hardware cursor over pixels that already contain one.
    pub(crate) fn can_fuse_with(&self, job: &super::KmsCommitJob) -> bool {
        let dependencies = super::dependency::CommitDependencies::from_job(job);
        self.can_fuse_with_dependencies(job, dependencies.as_ref())
    }

    pub(super) fn can_fuse_with_dependencies(
        &self,
        job: &super::KmsCommitJob,
        dependencies: Option<&super::dependency::CommitDependencies>,
    ) -> bool {
        use crate::native_output::{OutputTransactionContent, PrimaryPlaneAssignment};
        if !job.primary_coverage.is_complete()
            || self.transaction.output_id() != job.output_id
            || self.transaction.output_generation() != job.output_epoch.get()
            || self.crtc_id != job.crtc_id
            || self.transaction.reservation() != job.reservation
            || self.validation_base != job.validation_base
            || self.transaction.presentation_mode() != job.presentation_mode()
            || self.transaction.content_type() != job.content_type()
            || !matches!(self.transaction.content(), OutputTransactionContent::PlaneDelta { .. })
            || !matches!(self.transaction.planes().primary(), PrimaryPlaneAssignment::Unchanged)
            || matches!(self.assignment, CursorPlaneAssignment::Unchanged)
            || job.presentation_mode().is_async()
        {
            return false;
        }
        if matches!(
            job.primary_cursor_presentation,
            super::KmsPrimaryCursorPresentation::Promote(state)
                if state.delivery == PresentedCursorDelivery::Software
        ) && matches!(self.assignment, CursorPlaneAssignment::Atomic { state: Some(ref state), .. } if state.visible)
        {
            return false;
        }
        let framebuffer = match &self.assignment {
            CursorPlaneAssignment::Atomic { state: Some(state), .. } => state.framebuffer_id,
            _ => None,
        };
        if !dependencies.is_some_and(|dependencies| {
            if matches!(job.cursor, super::KmsCursorUpdate::Unchanged) {
                dependencies.can_add_independent_cursor(framebuffer)
            } else {
                dependencies.can_replace_cursor(framebuffer)
            }
        }) {
            return false;
        }
        job.owners.cursor().is_none_or(|owner| self.revision.strictly_newer_than(owner.revision))
    }

    pub(crate) fn supersedes(&self, incoming: &Self) -> bool {
        self.transaction.output_id() == incoming.transaction.output_id()
            && self.transaction.output_generation() == incoming.transaction.output_generation()
            && self.crtc_id == incoming.crtc_id
            && self.deadline == incoming.deadline
            && self.validation_base == incoming.validation_base
            && self.coupling == incoming.coupling
            && self.revision.strictly_newer_than(incoming.revision)
    }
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
