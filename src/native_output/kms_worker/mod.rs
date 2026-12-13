#![allow(dead_code)]

mod bundle;
mod color_transport;
pub(crate) use color_transport::KmsColorProgram;
mod cursor_sidecar;
mod deferred_cursor;
pub(crate) use deferred_cursor::{DeferredCursorAdmission, deferred_cursor_has_headroom};
mod cursor_motion;
pub(crate) mod cursor_program;
pub(crate) use cursor_motion::{CursorPreviewPublisher, CursorPreviewWindow};
mod motion_authority;
mod dependency;
mod metrics;
mod payload;
mod policy;
mod queue;
pub(crate) use queue::new_worker_event_batch;
mod thread;
mod test_cache;
mod timing;

pub(crate) use metrics::{
    SignedTimingSummarySnapshot, TimingSummarySnapshot, WorkerTimingMetrics, WorkerTimingSnapshot,
};
#[cfg(test)]
pub(crate) use payload::KmsCommitPayloadError;
pub(crate) use payload::{
    EstablishedKmsBase, KmsCommitJob, KmsCommitTestPolicy, KmsCursorUpdate,
    KmsOverlayUpdate, KmsPrimaryCursorPresentation, KmsPrimaryUpdate, KmsSubmittedOwnership,
    KmsTestOnlyPolicy,
    KmsValidationBase, ValidationBaseDisposition, validation_base_ready,
};
pub(crate) use policy::{
    KmsCommitWorkerPolicy, KmsCommitWorkerStartup, KmsCommitWorkerStartupError,
    KmsCommitWorkerTransport, kms_worker_doctor_severity,
};
#[cfg(test)]
pub(crate) use queue::AttachablePrimaryPhase;
#[cfg(test)]
pub(crate) use queue::KmsWorkerForcedShutdownDisposition;
pub(crate) use queue::{
    AttachablePrimary, CursorSidecarOfferError, KmsCommitAdmissionPermit, KmsCommitEnqueueFailure,
    KmsWorkerAdmissionError, KmsWorkerFatalJob, KmsWorkerQueuedCancellation, PendingBundleSnapshot,
    WorkerInFlight, WorkerMetricsSnapshot,
};
#[cfg(test)]
pub(crate) use thread::{KmsCommitExecutor, KmsWorkerSubmission, KmsWorkerSubmitFailure};
pub(crate) use thread::{
    KmsCommitWorkerHandle, KmsWorkerEvent, KmsWorkerQuiesceHandle, ValidationBaseInvalidationReason,
    HeldCommitPolicy, held_commit_policy, set_held_commit_policy,
    reactive_cursor_latch_enabled, set_reactive_cursor_latch,
};
#[cfg(test)]
pub(crate) use timing::KmsWorkerDispatchModel;
pub(crate) use timing::{
    DISPATCH_GUARD_NS, KmsDispatchModels, KmsServiceClass,
    KmsWorkerDispatchTailObservation,
};

#[cfg(test)]
mod direct_lease_tests;
#[cfg(test)]
mod output_identity_tests;
#[cfg(test)]
mod signal_tests;
#[cfg(test)]
mod task4_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod timing_tests;
#[cfg(test)]
mod worker_pacing_tests;
pub(crate) use bundle::KmsCursorOwner;
#[cfg(test)]
pub(crate) use bundle::KmsPrimaryOwner;
pub(crate) use bundle::{KmsBundleOwners, KmsCommitBundleIdentity};
pub(crate) use dependency::{ProtectedFixedClaim, fixed_admission_fits, fixed_offer_can_admit_before};
pub(crate) use cursor_sidecar::CursorSidecarCoupling;
pub(crate) use cursor_sidecar::{CursorSidecar, CursorSidecarMailbox, CursorSidecarReturnReason};

pub(crate) fn cursor_fusion_blocker_metrics(snapshot: &WorkerMetricsSnapshot) -> impl Iterator<Item = (&'static str, u64)> + '_ {
    cursor_sidecar::CursorFusionBlocker::ALL.into_iter().map(move |blocker| {
        (blocker.metric_name(), snapshot.cursor_fusion_blockers[blocker as usize])
    })
}

pub(crate) fn hol_blocker_metrics(snapshot: &WorkerMetricsSnapshot) -> impl Iterator<Item = (&'static str, u64)> + '_ {
    queue::IndependentLaneBlocker::ALL.into_iter().map(move |blocker| {
        (blocker.metric_name(), snapshot.hol_blockers[blocker as usize])
    })
}
