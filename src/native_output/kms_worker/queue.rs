//! Bounded admission and lossless result delivery for the Atomic submit worker.

use super::payload::KmsCommitPayloadError;
use super::{
    CursorSidecar, CursorSidecarMailbox, EstablishedKmsBase, KmsCommitBundleIdentity, KmsCommitJob,
    KmsValidationBase, KmsWorkerEvent, ValidationBaseDisposition, WorkerTimingMetrics,
    WorkerTimingSnapshot,
};
use crate::native_output::DirectScanoutCandidateKey;
use crate::native_output::presentation::transaction::FramePresentationReservation;
use oblivion_one::native::presentation_deadline::PresentationTarget;
use std::sync::mpsc::SyncSender;
use std::{
    collections::VecDeque,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, LockResult, TryLockResult, TryLockError, PoisonError,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::Instant,
};

pub(crate) const QUEUED_JOB_CAPACITY: usize = 1;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndependentLaneBlocker {
    Contended,
    Lifecycle,
    KernelOwned,
    Executing,
    Queued,
    Reservation,
    Sidecar,
    Probe,
}

impl IndependentLaneBlocker {
    pub(super) const COUNT: usize = 8;
    pub(super) const ALL: [Self; Self::COUNT] = [
        Self::Contended, Self::Lifecycle, Self::KernelOwned, Self::Executing,
        Self::Queued, Self::Reservation, Self::Sidecar, Self::Probe,
    ];
    pub(super) const fn metric_name(self) -> &'static str {
        match self {
            Self::Contended => "hol_blocked_contention",
            Self::Lifecycle => "hol_blocked_lifecycle",
            Self::KernelOwned => "hol_blocked_kernel",
            Self::Executing => "hol_blocked_executing",
            Self::Queued => "hol_blocked_queued",
            Self::Reservation => "hol_blocked_reservation",
            Self::Sidecar => "hol_blocked_sidecar",
            Self::Probe => "hol_blocked_probe",
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct WorkerMetrics {
    pub(crate) timing: WorkerTimingMetrics,
    pub(crate) jobs_enqueued: AtomicU64,
    pub(crate) jobs_submitted: AtomicU64,
    pub(crate) jobs_rejected: AtomicU64,
    pub(crate) queue_full: AtomicU64,
    pub(super) hol_blockers: [AtomicU64; IndependentLaneBlocker::COUNT],
    pub(crate) hol_ready_cursor_admissions: AtomicU64,
    pub(crate) hol_ready_overlay_admissions: AtomicU64,
    pub(crate) hol_pending_fence_admissions: AtomicU64,
    pub(crate) hol_fairness_blocks: AtomicU64,
    pub(crate) fence_speculation_blocks: AtomicU64,
    pub(crate) fence_hold_ready: AtomicU64,
    pub(crate) fence_hold_timeout: AtomicU64,
    pub(crate) fence_hold_unqualified: AtomicU64,
    pub(crate) fence_prediction_early_handoffs: AtomicU64,
    pub(crate) deadline_preflight_blocks: AtomicU64,
    pub(crate) deadline_publication_blocks: AtomicU64,
    pub(crate) deadline_congestion_blocks: AtomicU64,
    pub(crate) deadline_opportunity_repairs: AtomicU64,
    pub(crate) queue_pressure_limited_cycles: AtomicU64,
    pub(crate) admission_contention: AtomicU64,
    pub(crate) busy_deferrals: AtomicU64,
    pub(crate) busy_retries: AtomicU64,
    pub(crate) busy_exhausted: AtomicU64,
    pub(crate) late_wakeups: AtomicU64,
    pub(crate) deadline_wait_spurious_wakeups: AtomicU64,
    pub(crate) submit_duration_ns_total: AtomicU64,
    pub(crate) submit_duration_ns_max: AtomicU64,
    pub(crate) queue_wait_ns_total: AtomicU64,
    pub(crate) queue_wait_ns_max: AtomicU64,
    pub(crate) pageflip_timeouts: AtomicU64,
    pub(crate) main_thread_stalls: AtomicU64,
    pub(crate) driver_timeout_suspicions: AtomicU64,
    pub(crate) result_mismatches: AtomicU64,
    pub(crate) fatal_events: AtomicU64,
    pub(crate) quiesce_count: AtomicU64,
    pub(crate) quiesce_ns_total: AtomicU64,
    pub(crate) join_ns_total: AtomicU64,
    pub(crate) input_fence_retry_attempts: AtomicU64,
    pub(crate) input_fence_retry_preserved: AtomicU64,
    pub(crate) scheduler_queued_cancellations: AtomicU64,
    pub(crate) scheduler_cancel_mismatches: AtomicU64,
    pub(crate) cursor_pageflip_acks: AtomicU64,
    pub(crate) primary_pageflip_acks: AtomicU64,
    pub(crate) overlay_pageflip_acks: AtomicU64,
    pub(crate) duplicate_pageflip_acks: AtomicU64,
    pub(crate) eventfd_notification_failures: AtomicU64,
    pub(crate) eventfd_writes: AtomicU64,
    pub(crate) eventfd_coalesced: AtomicU64,
    pub(crate) result_queue_growths: AtomicU64,
    pub(crate) unnotified_fatal_health_checks: AtomicU64,
    pub(crate) runtime_queue_depth: AtomicU64,
    pub(crate) runtime_queue_depth_max: AtomicU64,
    pub(crate) runtime_kernel_inflight: AtomicU64,
    pub(crate) shutdown_admission_stops: AtomicU64,
    pub(crate) shutdown_queued_jobs_returned: AtomicU64,
    pub(crate) shutdown_queued_jobs_settled: AtomicU64,
    pub(crate) shutdown_ack_suppressed_next_submit: AtomicU64,
    pub(crate) shutdown_inflight_abandons: AtomicU64,
    pub(crate) cursor_worker_jobs_queued: AtomicU64,
    pub(crate) cursor_worker_submits_confirmed: AtomicU64,
    pub(crate) cursor_worker_rejections_retryable: AtomicU64,
    pub(crate) cursor_worker_rejections_fallback: AtomicU64,
    pub(crate) cursor_worker_arbitration_consumed: AtomicU64,
    pub(crate) cursor_worker_epoch_mismatches: AtomicU64,
    pub(crate) cursor_sidecars_materialized: AtomicU64,
    pub(crate) cursor_sidecars_replaced: AtomicU64,
    pub(crate) cursor_fusion_test_fallbacks: AtomicU64,
    pub(crate) cursor_fusion_submitted: AtomicU64,
    pub(crate) cursor_fusion_with_overlays_submitted: AtomicU64,
    pub(crate) cursor_coalescing_stale: AtomicU64,
    pub(crate) cursor_coalescing_duplicates: AtomicU64,
    pub(crate) cursor_coalescing_compatible: AtomicU64,
    pub(crate) cursor_coalescing_domain_changes: AtomicU64,
    pub(crate) cursor_sidecars_claimed: AtomicU64,
    pub(super) cursor_fusion_blockers: [AtomicU64; super::cursor_sidecar::CursorFusionBlocker::COUNT],
    pub(crate) cursor_sidecars_promoted: AtomicU64,
    pub(crate) cursor_sidecars_missed_freeze: AtomicU64,
    pub(crate) cursor_motion_samples_exact: AtomicU64,
    pub(crate) cursor_motion_samples_newer: AtomicU64,
    pub(crate) cursor_motion_samples_incompatible: AtomicU64,
    pub(crate) cursor_motion_samples_unknown: AtomicU64,
    pub(crate) cursor_motion_latched: AtomicU64,
    pub(crate) cursor_motion_combined_latched: AtomicU64,
    pub(crate) cursor_motion_claim_revoked: AtomicU64,
    pub(crate) cursor_motion_deadline_blocks: AtomicU64,
    pub(crate) cursor_motion_proof_blocks: AtomicU64,
    pub(crate) cursor_motion_preview_latched: AtomicU64,
    pub(crate) cursor_motion_authoritative_latched: AtomicU64,
    pub(crate) cursor_motion_driver_fallbacks: AtomicU64,
    pub(crate) property_delta_omissions: AtomicU64,
    pub(crate) overlay_test_cache_hits: AtomicU64,
    pub(crate) overlay_rejection_cache_hits: AtomicU64,
    pub(crate) overlay_rejection_cache_records: AtomicU64,
    pub(crate) overlay_subset_retries: AtomicU64,
    pub(crate) overlay_full_fallbacks: AtomicU64,
    pub(crate) property_delta_invalidations: AtomicU64,
    pub(crate) cursor_sidecar_promotion_deferrals: AtomicU64,
    pub(crate) worker_pacing_submits_confirmed: AtomicU64,
    pub(crate) worker_pacing_pre_submit_rejections: AtomicU64,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WorkerMetricsSnapshot {
    pub(crate) timing: WorkerTimingSnapshot,
    pub(crate) jobs_enqueued: u64,
    pub(crate) jobs_submitted: u64,
    pub(crate) jobs_rejected: u64,
    pub(crate) queue_full: u64,
    pub(crate) hol_blockers: [u64; IndependentLaneBlocker::COUNT],
    pub(crate) hol_ready_cursor_admissions: u64,
    pub(crate) hol_ready_overlay_admissions: u64,
    pub(crate) hol_pending_fence_admissions: u64,
    pub(crate) hol_fairness_blocks: u64,
    pub(crate) fence_speculation_blocks: u64,
    pub(crate) fence_hold_ready: u64,
    pub(crate) fence_hold_timeout: u64,
    pub(crate) fence_hold_unqualified: u64,
    pub(crate) fence_prediction_early_handoffs: u64,
    pub(crate) deadline_preflight_blocks: u64,
    pub(crate) deadline_publication_blocks: u64,
    pub(crate) deadline_congestion_blocks: u64,
    pub(crate) deadline_opportunity_repairs: u64,
    pub(crate) queue_pressure_limited_cycles: u64,
    pub(crate) admission_contention: u64,
    pub(crate) busy_deferrals: u64,
    pub(crate) busy_retries: u64,
    pub(crate) busy_exhausted: u64,
    pub(crate) late_wakeups: u64,
    pub(crate) deadline_wait_spurious_wakeups: u64,
    pub(crate) submit_duration_ns_total: u64,
    pub(crate) submit_duration_ns_max: u64,
    pub(crate) queue_wait_ns_total: u64,
    pub(crate) queue_wait_ns_max: u64,
    pub(crate) pageflip_timeouts: u64,
    pub(crate) main_thread_stalls: u64,
    pub(crate) driver_timeout_suspicions: u64,
    pub(crate) result_mismatches: u64,
    pub(crate) fatal_events: u64,
    pub(crate) quiesce_count: u64,
    pub(crate) quiesce_ns_total: u64,
    pub(crate) join_ns_total: u64,
    pub(crate) input_fence_retry_attempts: u64,
    pub(crate) input_fence_retry_preserved: u64,
    pub(crate) scheduler_queued_cancellations: u64,
    pub(crate) scheduler_cancel_mismatches: u64,
    pub(crate) cursor_pageflip_acks: u64,
    pub(crate) primary_pageflip_acks: u64,
    pub(crate) overlay_pageflip_acks: u64,
    pub(crate) duplicate_pageflip_acks: u64,
    pub(crate) eventfd_notification_failures: u64,
    pub(crate) eventfd_writes: u64,
    pub(crate) eventfd_coalesced: u64,
    pub(crate) result_queue_growths: u64,
    pub(crate) unnotified_fatal_health_checks: u64,
    pub(crate) runtime_queue_depth: u64,
    pub(crate) runtime_queue_depth_max: u64,
    pub(crate) runtime_kernel_inflight: u64,
    pub(crate) shutdown_admission_stops: u64,
    pub(crate) shutdown_queued_jobs_returned: u64,
    pub(crate) shutdown_queued_jobs_settled: u64,
    pub(crate) shutdown_ack_suppressed_next_submit: u64,
    pub(crate) shutdown_inflight_abandons: u64,
    pub(crate) cursor_worker_jobs_queued: u64,
    pub(crate) cursor_worker_submits_confirmed: u64,
    pub(crate) cursor_worker_rejections_retryable: u64,
    pub(crate) cursor_worker_rejections_fallback: u64,
    pub(crate) cursor_worker_arbitration_consumed: u64,
    pub(crate) cursor_worker_epoch_mismatches: u64,
    pub(crate) cursor_sidecars_materialized: u64,
    pub(crate) cursor_sidecars_replaced: u64,
    pub(crate) cursor_fusion_test_fallbacks: u64,
    pub(crate) cursor_fusion_submitted: u64,
    pub(crate) cursor_fusion_with_overlays_submitted: u64,
    pub(crate) cursor_coalescing_stale: u64,
    pub(crate) cursor_coalescing_duplicates: u64,
    pub(crate) cursor_coalescing_compatible: u64,
    pub(crate) cursor_coalescing_domain_changes: u64,
    pub(crate) cursor_sidecars_claimed: u64,
    pub(crate) cursor_fusion_blockers: [u64; super::cursor_sidecar::CursorFusionBlocker::COUNT],
    pub(crate) cursor_sidecars_promoted: u64,
    pub(crate) cursor_sidecars_missed_freeze: u64,
    pub(crate) cursor_motion_samples_exact: u64,
    pub(crate) cursor_motion_samples_newer: u64,
    pub(crate) cursor_motion_samples_incompatible: u64,
    pub(crate) cursor_motion_samples_unknown: u64,
    pub(crate) cursor_motion_latched: u64,
    pub(crate) cursor_motion_combined_latched: u64,
    pub(crate) cursor_motion_claim_revoked: u64,
    pub(crate) cursor_motion_deadline_blocks: u64,
    pub(crate) cursor_motion_proof_blocks: u64,
    pub(crate) cursor_motion_preview_latched: u64,
    pub(crate) cursor_motion_authoritative_latched: u64,
    pub(crate) cursor_motion_driver_fallbacks: u64,
    pub(crate) property_delta_omissions: u64,
    pub(crate) overlay_test_cache_hits: u64,
    pub(crate) overlay_rejection_cache_hits: u64,
    pub(crate) overlay_rejection_cache_records: u64,
    pub(crate) overlay_subset_retries: u64,
    pub(crate) overlay_full_fallbacks: u64,
    pub(crate) property_delta_invalidations: u64,
    pub(crate) cursor_sidecar_promotion_deferrals: u64,
    pub(crate) worker_pacing_submits_confirmed: u64,
    pub(crate) worker_pacing_pre_submit_rejections: u64,
}

impl WorkerMetrics {
    pub(crate) fn snapshot(&self) -> WorkerMetricsSnapshot {
        macro_rules! read {
            ($field:ident) => {
                self.$field.load(Ordering::Relaxed)
            };
        }
        WorkerMetricsSnapshot {
            timing: self.timing.snapshot(),
            jobs_enqueued: read!(jobs_enqueued),
            jobs_submitted: read!(jobs_submitted),
            jobs_rejected: read!(jobs_rejected),
            queue_full: read!(queue_full),
            hol_blockers: std::array::from_fn(|index| self.hol_blockers[index].load(Ordering::Relaxed)),
            hol_ready_cursor_admissions: read!(hol_ready_cursor_admissions),
            hol_ready_overlay_admissions: read!(hol_ready_overlay_admissions),
            hol_pending_fence_admissions: read!(hol_pending_fence_admissions),
            hol_fairness_blocks: read!(hol_fairness_blocks),
            fence_speculation_blocks: read!(fence_speculation_blocks),
            fence_hold_ready: read!(fence_hold_ready),
            fence_hold_timeout: read!(fence_hold_timeout),
            fence_hold_unqualified: read!(fence_hold_unqualified),
            fence_prediction_early_handoffs: read!(fence_prediction_early_handoffs),
            deadline_preflight_blocks: read!(deadline_preflight_blocks),
            deadline_publication_blocks: read!(deadline_publication_blocks),
            deadline_congestion_blocks: read!(deadline_congestion_blocks),
            deadline_opportunity_repairs: read!(deadline_opportunity_repairs),
            queue_pressure_limited_cycles: read!(queue_pressure_limited_cycles),
            admission_contention: read!(admission_contention),
            busy_deferrals: read!(busy_deferrals),
            busy_retries: read!(busy_retries),
            busy_exhausted: read!(busy_exhausted),
            late_wakeups: read!(late_wakeups),
            deadline_wait_spurious_wakeups: read!(deadline_wait_spurious_wakeups),
            submit_duration_ns_total: read!(submit_duration_ns_total),
            submit_duration_ns_max: read!(submit_duration_ns_max),
            queue_wait_ns_total: read!(queue_wait_ns_total),
            queue_wait_ns_max: read!(queue_wait_ns_max),
            pageflip_timeouts: read!(pageflip_timeouts),
            main_thread_stalls: read!(main_thread_stalls),
            driver_timeout_suspicions: read!(driver_timeout_suspicions),
            result_mismatches: read!(result_mismatches),
            fatal_events: read!(fatal_events),
            quiesce_count: read!(quiesce_count),
            quiesce_ns_total: read!(quiesce_ns_total),
            join_ns_total: read!(join_ns_total),
            input_fence_retry_attempts: read!(input_fence_retry_attempts),
            input_fence_retry_preserved: read!(input_fence_retry_preserved),
            scheduler_queued_cancellations: read!(scheduler_queued_cancellations),
            scheduler_cancel_mismatches: read!(scheduler_cancel_mismatches),
            cursor_pageflip_acks: read!(cursor_pageflip_acks),
            primary_pageflip_acks: read!(primary_pageflip_acks),
            overlay_pageflip_acks: read!(overlay_pageflip_acks),
            duplicate_pageflip_acks: read!(duplicate_pageflip_acks),
            eventfd_notification_failures: read!(eventfd_notification_failures),
            eventfd_writes: read!(eventfd_writes),
            eventfd_coalesced: read!(eventfd_coalesced),
            result_queue_growths: read!(result_queue_growths),
            unnotified_fatal_health_checks: read!(unnotified_fatal_health_checks),
            runtime_queue_depth: read!(runtime_queue_depth),
            runtime_queue_depth_max: read!(runtime_queue_depth_max),
            runtime_kernel_inflight: read!(runtime_kernel_inflight),
            shutdown_admission_stops: read!(shutdown_admission_stops),
            shutdown_queued_jobs_returned: read!(shutdown_queued_jobs_returned),
            shutdown_queued_jobs_settled: read!(shutdown_queued_jobs_settled),
            shutdown_ack_suppressed_next_submit: read!(shutdown_ack_suppressed_next_submit),
            shutdown_inflight_abandons: read!(shutdown_inflight_abandons),
            cursor_worker_jobs_queued: read!(cursor_worker_jobs_queued),
            cursor_worker_submits_confirmed: read!(cursor_worker_submits_confirmed),
            cursor_worker_rejections_retryable: read!(cursor_worker_rejections_retryable),
            cursor_worker_rejections_fallback: read!(cursor_worker_rejections_fallback),
            cursor_worker_arbitration_consumed: read!(cursor_worker_arbitration_consumed),
            cursor_worker_epoch_mismatches: read!(cursor_worker_epoch_mismatches),
            cursor_sidecars_materialized: read!(cursor_sidecars_materialized),
            cursor_sidecars_replaced: read!(cursor_sidecars_replaced),
            cursor_fusion_test_fallbacks: read!(cursor_fusion_test_fallbacks),
            cursor_fusion_submitted: read!(cursor_fusion_submitted),
            cursor_fusion_with_overlays_submitted: read!(cursor_fusion_with_overlays_submitted),
            cursor_coalescing_stale: read!(cursor_coalescing_stale),
            cursor_coalescing_duplicates: read!(cursor_coalescing_duplicates),
            cursor_coalescing_compatible: read!(cursor_coalescing_compatible),
            cursor_coalescing_domain_changes: read!(cursor_coalescing_domain_changes),
            cursor_sidecars_claimed: read!(cursor_sidecars_claimed),
            cursor_fusion_blockers: std::array::from_fn(|index| self.cursor_fusion_blockers[index].load(Ordering::Relaxed)),
            cursor_sidecars_promoted: read!(cursor_sidecars_promoted),
            cursor_sidecars_missed_freeze: read!(cursor_sidecars_missed_freeze),
            cursor_motion_samples_exact: read!(cursor_motion_samples_exact),
            cursor_motion_samples_newer: read!(cursor_motion_samples_newer),
            cursor_motion_samples_incompatible: read!(cursor_motion_samples_incompatible),
            cursor_motion_samples_unknown: read!(cursor_motion_samples_unknown),
            cursor_motion_latched: read!(cursor_motion_latched),
            cursor_motion_combined_latched: read!(cursor_motion_combined_latched),
            cursor_motion_claim_revoked: read!(cursor_motion_claim_revoked),
            cursor_motion_deadline_blocks: read!(cursor_motion_deadline_blocks),
            cursor_motion_proof_blocks: read!(cursor_motion_proof_blocks),
            cursor_motion_preview_latched: read!(cursor_motion_preview_latched),
            cursor_motion_authoritative_latched: read!(cursor_motion_authoritative_latched),
            cursor_motion_driver_fallbacks: read!(cursor_motion_driver_fallbacks),
            property_delta_omissions: read!(property_delta_omissions),
            overlay_test_cache_hits: read!(overlay_test_cache_hits),
            overlay_rejection_cache_hits: read!(overlay_rejection_cache_hits),
            overlay_rejection_cache_records: read!(overlay_rejection_cache_records),
            overlay_subset_retries: read!(overlay_subset_retries),
            overlay_full_fallbacks: read!(overlay_full_fallbacks),
            property_delta_invalidations: read!(property_delta_invalidations),
            cursor_sidecar_promotion_deferrals: read!(cursor_sidecar_promotion_deferrals),
            worker_pacing_submits_confirmed: read!(worker_pacing_submits_confirmed),
            worker_pacing_pre_submit_rejections: read!(worker_pacing_pre_submit_rejections),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsWorkerLifecycle {
    Running,
    Quiescing,
    ShutdownQuiescing,
    ShutdownAbandoning,
    Stopped,
    Fatal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsWorkerPhase {
    Idle,
    DequeuedWaitingPredecessor,
    CollectingSidecar,
    FrozenForValidation,
    TestOnly,
    SubmitIoctl,
    KernelInFlight,
}

#[derive(Debug)]
pub(crate) enum KmsWorkerQueuedCancellation {
    Cancelled(Box<KmsCommitJob>),
    NotQueued { phase: KmsWorkerPhase },
    IdentityMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttachablePrimaryPhase {
    Queued,
    DequeuedWaitingPredecessor,
    CollectingSidecar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PendingBundleSnapshot {
    MutablePreFreeze {
        primary_transaction_id: crate::native_output::OutputTransactionId,
    },
    Frozen(KmsCommitBundleIdentity),
    InFlight(KmsCommitBundleIdentity),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttachablePrimary {
    pub(crate) transaction_id: crate::native_output::OutputTransactionId,
    pub(crate) bundle_identity: KmsCommitBundleIdentity,
    pub(crate) cursor_revision: Option<crate::native_output::presentation::plane::CursorRevision>,
    pub(crate) validation_base: KmsValidationBase,
    pub(crate) output_generation: u64,
    pub(crate) crtc_id: u32,
    pub(crate) target: PresentationTarget,
    pub(crate) phase: AttachablePrimaryPhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsWorkerAdmissionError {
    DuplicateCandidate,
    QueueFull,
    AdmissionContention,
    DeadlineBudget,
    DriverCongestion,
    Quiescing,
    ShutdownQuiescing,
    Stopped,
    Fatal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsCommitEnqueueFailure {
    Admission(KmsWorkerAdmissionError),
    InvalidPayload(KmsCommitPayloadError),
}

#[derive(Debug)]
pub(crate) struct KmsCommitEnqueueError {
    pub(crate) job: KmsCommitJob,
    pub(crate) failure: KmsCommitEnqueueFailure,
}

#[derive(Debug)]
pub(crate) struct CursorSidecarOfferError {
    pub(crate) sidecar: Box<CursorSidecar>,
    pub(crate) reason: KmsWorkerAdmissionError,
}

#[derive(Debug)]
pub(crate) struct KmsWorkerFatalJob {
    pub(crate) job: KmsCommitJob,
    pub(crate) uncertain_submit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkerInFlight {
    pub(crate) primary_geometry: Option<oblivion_one::native::kms::AtomicPlaneGeometry>,
    pub(crate) bundle: KmsCommitBundleIdentity,
    pub(crate) presentation_properties: Option<(
        oblivion_one::compositor::OutputPresentationMode,
        oblivion_one::compositor::DrmContentType,
    )>,
    pub(crate) token: oblivion_one::native::kms::PageFlipToken,
    pub(crate) transaction_id: crate::native_output::OutputTransactionId,
    pub(crate) output_generation: u64,
    pub(crate) kind: crate::native_output::runtime::AtomicCommitKind,
    pub(crate) direct_content_key: Option<DirectScanoutCandidateKey>,
    pub(crate) submit_returned_at_ns: u64,
    pub(crate) pacing_ticket: Option<crate::native_output::pacing::WorkerPacingTicket>,
}

#[derive(Debug)]
pub(crate) struct KmsWorkerShutdownSnapshot {
    pub(crate) queued_job: Option<KmsCommitJob>,
    pub(crate) inflight: Option<WorkerInFlight>,
    pub(crate) pending_sidecar: Option<CursorSidecar>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsWorkerForcedShutdownDisposition {
    InFlightAbandoned,
    CompletedAfterTimeout,
    AlreadyAbandoned,
    AlreadyStopped,
}

impl KmsWorkerForcedShutdownDisposition {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::InFlightAbandoned => "shutdown_inflight_abandoned",
            Self::CompletedAfterTimeout => "shutdown_inflight_completed_after_timeout",
            Self::AlreadyAbandoned => "shutdown_inflight_already_abandoned",
            Self::AlreadyStopped => "shutdown_worker_already_stopped",
        }
    }
}

#[derive(Debug)]
pub(crate) struct KmsWorkerForcedShutdown {
    pub(crate) queued_job: Option<KmsCommitJob>,
    pub(crate) inflight: Option<WorkerInFlight>,
    pub(crate) pending_sidecar: Option<CursorSidecar>,
    pub(crate) disposition: KmsWorkerForcedShutdownDisposition,
}

// Identity is assigned once, at construction, not on the frame path.
// PID + realtime birth + serial distinguishes concurrent heads and restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WorkerInstance {
    pub(super) process_id: u32,
    pub(super) born_ns: u64,
    pub(super) serial: u64,
}

impl WorkerInstance {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            process_id: std::process::id(),
            born_ns: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).ok()
                .and_then(|time| u64::try_from(time.as_nanos()).ok()).unwrap_or(0),
            serial: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }
}

#[derive(Debug)]
pub(crate) struct WorkerShared {
    pub(super) instance: WorkerInstance,
    pub(crate) state: WorkerStateMutex,
    // Single live permit; only its owner may release it without the state mutex.
    reservation_live: Arc<AtomicBool>,
    // Serializes shutdown admission with the complete submit ownership
    // transition: successful ioctl return through WorkerInFlight publication.
    pub(crate) submit_gate: Mutex<()>,
    pub(crate) vrr_owner_epoch: std::sync::OnceLock<Arc<AtomicU64>>,
    pub(super) cursor_motion: super::cursor_motion::CursorMotionMailbox,
    pub(super) cursor_preview: Arc<super::cursor_motion::CursorMotionMailbox>,
    pub(super) cursor_preview_window: Arc<super::motion_authority::MotionAuthority>,
    pub(crate) work_wakeup: Condvar,
    pub(super) idle_worker: std::sync::OnceLock<std::thread::Thread>,
    // Used only by the worker's planned-submit deadline sleep. Cursor offers,
    // queue traffic and pageflip acks never wake it; only lifecycle exits do.
    pub(crate) deadline_wakeup: Condvar,
    // Optional interrupt for the bounded fence-aware adaptive hold. The
    // descriptor is never drained: a quiescing worker cannot restart.
    pub(crate) deadline_cancel_fd: Option<OwnedFd>,
    pub(crate) results: Mutex<VecDeque<KmsWorkerEvent>>,
    pub(crate) fatal_jobs: Mutex<Vec<KmsWorkerFatalJob>>,
    pub(crate) result_fd: OwnedFd,
    pub(crate) metrics: WorkerMetrics,
    pub(crate) fatal_reason_code: AtomicU64,
    pub(crate) overlay_hint_pending: std::sync::atomic::AtomicBool,
    pub(crate) overlay_hints: Mutex<smallvec::SmallVec<[crate::native_output::scanout::OverlayRejectionHint; 8]>>,
    #[cfg(test)]
    pub(crate) dequeue_pause: Mutex<Option<Arc<DequeuePause>>>,
    #[cfg(test)]
    pub(crate) collecting_pause: Mutex<Option<Arc<DequeuePause>>>,
    #[cfg(test)]
    pub(crate) frozen_pause: Mutex<Option<Arc<DequeuePause>>>,
    #[cfg(test)]
    pub(crate) post_submit_pause: Mutex<Option<Arc<DequeuePause>>>,
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct DequeuePause {
    selected: (Mutex<bool>, Condvar),
    released: (Mutex<bool>, Condvar),
}

#[cfg(test)]
impl DequeuePause {
    pub(crate) fn wait_until_selected(&self) {
        let (selected, wakeup) = (&self.selected.0, &self.selected.1);
        let mut selected = selected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !*selected {
            selected = wakeup
                .wait(selected)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub(crate) fn release(&self) {
        let mut released = self
            .released
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *released = true;
        self.released.1.notify_all();
    }

    pub(crate) fn pause(&self) {
        let mut selected = self
            .selected
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *selected = true;
        self.selected.1.notify_all();
        drop(selected);

        let mut released = self
            .released
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !*released {
            released = self
                .released
                .1
                .wait(released)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

/// A contended publisher transfers the same reservation through preallocated
/// storage. It never waits for the worker state mutex or allocates a job.
/// Only a state-mutex owner imports or closes this mailbox.
pub(crate) struct WorkerStateMutex {
    inner: Mutex<WorkerState>,
    handoff: Mutex<Option<KmsCommitJob>>,
    publication: AtomicU8,
}

const PUBLICATION_EMPTY: u8 = 0;
const PUBLICATION_READY: u8 = 1;
const PUBLICATION_QUIESCING: u8 = 2;
const PUBLICATION_SHUTDOWN: u8 = 3;
const PUBLICATION_STOPPED: u8 = 4;
const PUBLICATION_FATAL: u8 = 5;

impl std::fmt::Debug for WorkerStateMutex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Debug inspection must not contend with the private handoff slot.
        f.debug_struct("WorkerStateMutex")
            .field("publication", &self.publication.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl WorkerStateMutex {
    fn new(state: WorkerState) -> Self {
        Self {
            inner: Mutex::new(state),
            handoff: Mutex::new(None),
            publication: AtomicU8::new(PUBLICATION_EMPTY),
        }
    }

    /// The reservation excludes other publishers. A consumer only touches
    /// storage after READY is published, with this guard already released.
    /// Conversely, import releases this guard before granting new credit.
    fn handoff_guard(&self) -> MutexGuard<'_, Option<KmsCommitJob>> {
        match self.handoff.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => {
                unreachable!("exclusive KMS handoff ownership violated")
            }
        }
    }

    fn defer(&self, job: KmsCommitJob) -> Result<(), (KmsCommitJob, KmsWorkerAdmissionError)> {
        {
            let mut handoff = self.handoff_guard();
            assert!(handoff.is_none(), "KMS handoff slot already occupied");
            *handoff = Some(job);
        }
        match self.publication.compare_exchange(
            PUBLICATION_EMPTY, PUBLICATION_READY, Ordering::AcqRel, Ordering::Acquire,
        ) {
            Ok(_) => Ok(()),
            Err(closed) => {
                // Closing EMPTY does not touch storage. The producer keeps
                // sole ownership and returns the exact unsubmitted job.
                let job = self.handoff_guard().take().expect("unpublished handoff remains owned");
                let reason = match closed {
                    PUBLICATION_QUIESCING => KmsWorkerAdmissionError::Quiescing,
                    PUBLICATION_SHUTDOWN => KmsWorkerAdmissionError::ShutdownQuiescing,
                    PUBLICATION_STOPPED => KmsWorkerAdmissionError::Stopped,
                    PUBLICATION_FATAL => KmsWorkerAdmissionError::Fatal,
                    _ => unreachable!("a second publication cannot share one reservation"),
                };
                Err((job, reason))
            }
        }
    }

    fn import_ready(&self, state: &mut WorkerState) {
        let job = self.handoff_guard().take().expect("published handoff remains owned");
        debug_assert_eq!(state.reserved_count(), 1);
        state.establish_job_base(&job);
        state.publish_reserved_job(job);
        state.reserved_direct_content_key = None;
        // No reference to the handoff slot survives this release.
        state.reservation_live.store(false, Ordering::Release);
    }

    fn import(&self, state: &mut WorkerState) {
        if self.publication.load(Ordering::Acquire) == PUBLICATION_READY
            && self.publication.compare_exchange(
                PUBLICATION_READY, PUBLICATION_EMPTY, Ordering::AcqRel, Ordering::Acquire,
            ).is_ok()
        {
            self.import_ready(state);
        }
    }

    /// Linearize shutdown against a publisher without waiting for it.
    /// A publication before the exchange is returned through normal shutdown
    /// ownership; a publication after it fails with the original job.
    pub(super) fn close_publication(&self, state: &mut WorkerState, lifecycle: KmsWorkerLifecycle) {
        let closed = match lifecycle {
            KmsWorkerLifecycle::Quiescing => PUBLICATION_QUIESCING,
            KmsWorkerLifecycle::ShutdownQuiescing | KmsWorkerLifecycle::ShutdownAbandoning => PUBLICATION_SHUTDOWN,
            KmsWorkerLifecycle::Stopped => PUBLICATION_STOPPED,
            KmsWorkerLifecycle::Fatal => PUBLICATION_FATAL,
            KmsWorkerLifecycle::Running => unreachable!("running worker cannot close publication"),
        };
        if self.publication.swap(closed, Ordering::AcqRel) == PUBLICATION_READY {
            self.import_ready(state);
        }
    }

    pub(crate) fn lock(&self) -> LockResult<MutexGuard<'_, WorkerState>> {
        match self.inner.lock() {
            Ok(mut guard) => { self.import(&mut guard); Ok(guard) }
            Err(error) => {
                let mut guard = error.into_inner();
                self.import(&mut guard);
                Err(PoisonError::new(guard))
            }
        }
    }

    pub(crate) fn try_lock(&self) -> TryLockResult<MutexGuard<'_, WorkerState>> {
        match self.inner.try_lock() {
            Ok(mut guard) => { self.import(&mut guard); Ok(guard) }
            Err(TryLockError::Poisoned(error)) => {
                let mut guard = error.into_inner();
                self.import(&mut guard);
                Err(TryLockError::Poisoned(PoisonError::new(guard)))
            }
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
        }
    }
}

#[derive(Debug)]
pub(crate) struct WorkerState {
    pub(crate) lifecycle: KmsWorkerLifecycle,
    pub(crate) queued: Option<KmsCommitJob>,
    reservation_live: Arc<AtomicBool>,
    // Protected by state; ignored whenever the atomic reservation is not live.
    reserved_direct_content_key: Option<DirectScanoutCandidateKey>,
    pub(crate) executing: bool,
    pub(crate) executing_direct_content_key: Option<DirectScanoutCandidateKey>,
    pub(crate) executing_primary_transaction_id: Option<crate::native_output::OutputTransactionId>,
    pub(crate) executing_bundle_identity: Option<KmsCommitBundleIdentity>,
    pub(crate) executing_primary: Option<AttachablePrimary>,
    pub(super) executing_overlay: Option<AttachablePrimary>,
    pub(super) overlay_cursor_fusion_enabled: bool,
    pub(crate) inflight: Option<WorkerInFlight>,
    pub(crate) phase: KmsWorkerPhase,
    pub(crate) cursor_sidecar: CursorSidecarMailbox,
    pub(crate) established_base: Option<EstablishedKmsBase>,
    pub(super) invalidated_predecessor: Option<KmsCommitBundleIdentity>,
    pub(crate) confirmed_presentation: Option<ConfirmedPresentationProperties>,
    pub(crate) color: super::color_transport::ColorFlipLedger,
    // Only acknowledged hardware state may suppress an overlay property
    // write. Pending assignments remain private until the exact flip ACK.
    pub(crate) confirmed_cursor: Option<oblivion_one::native::kms::AtomicCursorVisualState>,
    pub(crate) pending_cursor: Option<oblivion_one::native::kms::AtomicCursorVisualState>,
    pub(crate) confirmed_overlays: ConfirmedOverlayAssignments,
    pub(crate) pending_overlays: ConfirmedOverlayAssignments,
    // Explicit detach evidence, not an inference from absent attachments.
    pub(super) confirmed_detaches: ConfirmedOverlayAssignments,
    pub(super) pending_detaches: ConfirmedOverlayAssignments,
    pub(crate) property_deltas_enabled: bool,
    pub(crate) primary_geometry_probe: Option<KmsPrimaryGeometryProbe>,
    pub(crate) primary_geometry_probe_executing: bool,
}

impl WorkerState {
    pub(crate) fn reserved_count(&self) -> usize {
        usize::from(self.reservation_live.load(Ordering::Acquire))
    }

    pub(crate) fn queued_count(&self) -> usize {
        usize::from(self.queued.is_some())
    }

    fn reserve_slot(&mut self, key: Option<DirectScanoutCandidateKey>) {
        debug_assert_eq!(self.reserved_count(), 0);
        debug_assert!(self.queued.is_none());
        self.reserved_direct_content_key = key;
        self.reservation_live.store(true, Ordering::Release);
    }

    fn establish_job_base(&mut self, job: &KmsCommitJob) {
        if self.established_base.is_none()
            && let KmsValidationBase::Presented { snapshot, output_id, output_generation, crtc_id } = job.validation_base
        {
            self.established_base = Some(EstablishedKmsBase::Presented {
                revision: snapshot.revision, output_id, output_generation, crtc_id,
            });
        }
    }

    fn publish_reserved_job(&mut self, job: KmsCommitJob) {
        assert!(self.queued.is_none(), "single-slot KMS queue already occupied");
        self.queued = Some(job);
    }
}

#[derive(Debug)]
pub(crate) struct KmsPrimaryGeometryProbe {
    pub(crate) framebuffer: oblivion_one::native::kms::FramebufferId,
    pub(crate) geometry: oblivion_one::native::kms::AtomicPlaneGeometry,
    pub(crate) content_type: oblivion_one::compositor::DrmContentType,
    pub(crate) response: SyncSender<Result<(), oblivion_one::native::kms::AtomicKmsError>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ConfirmedPresentationProperties {
    pub(crate) primary_geometry: Option<oblivion_one::native::kms::AtomicPlaneGeometry>,
    pub(crate) bundle: KmsCommitBundleIdentity,
    pub(crate) values: (
        oblivion_one::compositor::OutputPresentationMode,
        oblivion_one::compositor::DrmContentType,
    ),
}
/// The currently confirmed overlay writes, not client buffer ownership.
/// A live presented lease keeps its framebuffer ID from being recycled.
/// Keep only attachments: absence from this list does not prove a detach.
pub(crate) type ConfirmedOverlayAssignments =
    smallvec::SmallVec<[oblivion_one::native::kms::AtomicOverlayUpdate; 4]>;

pub(crate) fn next_overlay_assignments(
    mut confirmed: ConfirmedOverlayAssignments,
    updates: &[oblivion_one::native::kms::AtomicOverlayUpdate],
) -> ConfirmedOverlayAssignments {
    use oblivion_one::native::kms::AtomicOverlayUpdate;
    for &update in updates {
        confirmed.retain(|existing| existing.plane_id() != update.plane_id());
        if matches!(update, AtomicOverlayUpdate::Attach { .. }) {
            confirmed.push(update);
        }
    }
    confirmed
}

pub(super) fn next_confirmed_detaches(
    mut previous: ConfirmedOverlayAssignments,
    updates: &[oblivion_one::native::kms::AtomicOverlayUpdate],
) -> ConfirmedOverlayAssignments {
    use oblivion_one::native::kms::AtomicOverlayUpdate;
    for &update in updates {
        previous.retain(|known| known.plane_id() != update.plane_id());
        if matches!(update, AtomicOverlayUpdate::Detach { .. }) {
            previous.push(update);
        }
    }
    previous
}

impl ConfirmedPresentationProperties {
    pub(crate) fn exact_overlay_domain(self, job: &KmsCommitJob) -> bool {
        self.bundle.output_id == job.output_id
            && self.bundle.output_generation == job.output_epoch.get()
            && self.bundle.crtc_id == job.crtc_id
            && self.values == (job.presentation_mode(), job.content_type())
            && !job.presentation_mode().is_async()
    }

    /// Only exact, pageflip-confirmed state may elide geometry. Required
    /// qualification and a changed output lifetime always rewrite it.
    pub(crate) fn geometry_for_job(self, job: &KmsCommitJob)
        -> Option<oblivion_one::native::kms::AtomicPlaneGeometry>
    {
        self.for_job(job)?;
        self.primary_geometry.filter(|geometry| job.primary_geometry == Some(*geometry))
    }

    pub(crate) fn for_job(
        self,
        job: &KmsCommitJob,
    ) -> Option<(
        oblivion_one::compositor::OutputPresentationMode,
        oblivion_one::compositor::DrmContentType,
    )> {
        (self.bundle.output_id == job.output_id
            && self.bundle.output_generation == job.output_epoch.get()
            && self.bundle.crtc_id == job.crtc_id
            && matches!(job.test_policy.effective(), super::KmsTestOnlyPolicy::Skip)
            && !job.presentation_mode().is_async()
            && !self.values.0.is_async())
        .then_some(self.values)
    }
}
impl WorkerShared {
    pub(crate) fn invalidate_presentation_properties_locked(&self, state: &mut WorkerState) {
        state.color.invalidate();
        state.confirmed_cursor = None;
        state.pending_cursor = None;
        state.confirmed_overlays.clear();
        state.pending_overlays.clear();
        state.confirmed_detaches.clear();
        state.pending_detaches.clear();
        if state.confirmed_presentation.take().is_some() {
            self.metrics
                .property_delta_invalidations
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A rediscovery may change persistent values without advancing the
    /// output epoch. Disarm the optimization for this worker lifetime;
    /// even a flip already in flight cannot republish the old evidence.
    pub(crate) fn disable_property_deltas(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.property_deltas_enabled {
            state.property_deltas_enabled = false;
            self.invalidate_presentation_properties_locked(&mut state);
        }
    }

    pub(crate) fn cancel_queued_primary(
        &self,
        token: oblivion_one::native::kms::PageFlipToken,
        transaction_id: crate::native_output::OutputTransactionId,
        output_generation: u64,
        crtc_id: u32,
        reservation: FramePresentationReservation,
        frame_id: u64,
    ) -> KmsWorkerQueuedCancellation {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.queued.as_ref().is_some_and(|job| {
            job.kind.is_primary()
                && job.token == token
                && job.transaction_id == transaction_id
                && job.output_epoch.get() == output_generation
                && job.crtc_id == crtc_id
                && job.reservation == reservation
                && job.primary_frame_id() == Some(frame_id)
        }) {
            let job = state.queued.take().expect("queued job still exists");
            drop(state);
            self.wake_work();
            return KmsWorkerQueuedCancellation::Cancelled(Box::new(job));
        }
        if state.queued.as_ref().is_some_and(|job| {
            job.kind.is_primary()
                && job.reservation == reservation
                && job.output_epoch.get() == output_generation
                && job.crtc_id == crtc_id
        }) {
            return KmsWorkerQueuedCancellation::IdentityMismatch;
        }
        if state.executing_bundle_identity.is_some_and(|identity| {
            identity.token == token
                && identity.primary_transaction_id == Some(transaction_id)
                && identity.output_generation == output_generation
                && identity.crtc_id == crtc_id
        }) || state.inflight.as_ref().is_some_and(|inflight| {
            inflight.transaction_id == transaction_id
                && inflight.token == token
                && inflight.output_generation == output_generation
                && inflight.bundle.crtc_id == crtc_id
        }) {
            return KmsWorkerQueuedCancellation::NotQueued { phase: state.phase };
        }
        KmsWorkerQueuedCancellation::NotQueued { phase: state.phase }
    }

    pub(super) fn independent_lane_blocker(state: &WorkerState, allow_sidecar: bool) -> Option<IndependentLaneBlocker> {
        use IndependentLaneBlocker::*;
        if state.lifecycle != KmsWorkerLifecycle::Running { return Some(Lifecycle); }
        if state.inflight.is_some() { return Some(KernelOwned); }
        if state.executing { return Some(Executing); }
        if state.queued.is_some() { return Some(Queued); }
        if state.reserved_count() != 0 { return Some(Reservation); }
        if !allow_sidecar && state.cursor_sidecar.pending().is_some() { return Some(Sidecar); }
        if state.primary_geometry_probe.is_some() || state.primary_geometry_probe_executing
            || state.phase != KmsWorkerPhase::Idle { return Some(Probe); }
        None
    }

    /// Observation only. Exact reservation still occurs via the existing
    /// arbiter and worker permit; contention cannot stall the reactor.
    pub(super) fn independent_lane_available(&self, allow_sidecar: bool, track: bool) -> bool {
        let blocker = match self.state.try_lock() {
            Ok(state) => Self::independent_lane_blocker(&state, allow_sidecar),
            Err(TryLockError::Poisoned(_)) => Some(IndependentLaneBlocker::Lifecycle),
            Err(TryLockError::WouldBlock) => Some(IndependentLaneBlocker::Contended),
        };
        if track && let Some(blocker) = blocker {
            self.metrics.hol_blockers[blocker as usize].fetch_add(1, Ordering::Relaxed);
        }
        blocker.is_none()
    }

    pub(super) fn overlay_cursor_carrier_locked(state: &WorkerState) -> Option<AttachablePrimary> {
        if !state.overlay_cursor_fusion_enabled || state.lifecycle != KmsWorkerLifecycle::Running {
            return None;
        }
        if state.executing && matches!(state.phase, KmsWorkerPhase::DequeuedWaitingPredecessor | KmsWorkerPhase::CollectingSidecar)
            && let Some(carrier) = state.executing_overlay {
            return Some(carrier);
        }
        state.queued.as_ref().and_then(Self::overlay_cursor_carrier_for_job)
    }

    pub(super) fn overlay_cursor_carrier_for_job(job: &KmsCommitJob) -> Option<AttachablePrimary> {
        if !matches!(job.kind, crate::native_output::runtime::AtomicCommitKind::OverlayDelta { .. })
            || !matches!(job.primary, super::KmsPrimaryUpdate::Unchanged)
            || job.presentation_mode() != oblivion_one::compositor::OutputPresentationMode::Vsync
            || job.cursor_delivery == crate::native_output::presentation::plane::PresentedCursorDelivery::Software
        { return None; }
        Some(AttachablePrimary {
            transaction_id: job.owners.overlay_transaction_id()?,
            bundle_identity: job.identity(), cursor_revision: None,
            validation_base: job.validation_base, output_generation: job.output_epoch.get(),
            crtc_id: job.crtc_id, target: job.fixed_target().filter(|t| t.is_binding() && !t.estimated)?,
            phase: AttachablePrimaryPhase::Queued,
        })
    }

    pub(crate) fn attachable_primary(
        &self,
        output_generation: u64,
        crtc_id: u32,
        target: PresentationTarget,
    ) -> Option<AttachablePrimary> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::attachable_primary_locked(&state, output_generation, crtc_id, target)
    }

    pub(crate) fn attachable_primary_locked(
        state: &WorkerState,
        output_generation: u64,
        crtc_id: u32,
        target: PresentationTarget,
    ) -> Option<AttachablePrimary> {
        Self::attachable_primary_matching(state, output_generation, crtc_id, target, |_| true)
    }

    pub(crate) fn attachable_primary_matching(
        state: &WorkerState,
        output_generation: u64,
        crtc_id: u32,
        target: PresentationTarget,
        matches_domain: impl Fn(&AttachablePrimary) -> bool,
    ) -> Option<AttachablePrimary> {
        if !matches!(state.lifecycle, KmsWorkerLifecycle::Running) {
            return None;
        }
        let queued = state.queued.as_ref().and_then(|job| {
            if job.kind.is_primary()
                && matches!(job.primary, super::KmsPrimaryUpdate::Framebuffer { .. })
                && !job.presentation_mode().is_async()
                && job.output_epoch.get() == output_generation
                && job.crtc_id == crtc_id
                && job.fixed_target() == Some(target)
            {
                Some(AttachablePrimary {
                    transaction_id: job.owners.primary_transaction_id()?,
                    bundle_identity: job.identity(),
                    cursor_revision: job.owners.cursor().map(|owner| owner.revision),
                    validation_base: job.validation_base,
                    output_generation: job.output_epoch.get(),
                    crtc_id: job.crtc_id,
                    target,
                    phase: AttachablePrimaryPhase::Queued,
                })
            } else {
                None
            }
        });
        // Filter both lanes independently; an unrelated queued candidate
        // must not hide a matching carrier that has not frozen yet.
        state.executing_primary.filter(|primary| {
            primary.output_generation == output_generation
                && primary.crtc_id == crtc_id
                && primary.target == target
                && matches_domain(primary)
        }).or_else(|| queued.filter(matches_domain))
    }

    pub(crate) fn pending_bundle_snapshot(
        &self,
        output_generation: u64,
        crtc_id: u32,
    ) -> Option<PendingBundleSnapshot> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(inflight) = state.inflight {
            return (inflight.output_generation == output_generation
                && inflight.bundle.crtc_id == crtc_id)
                .then_some(PendingBundleSnapshot::InFlight(inflight.bundle));
        }
        if state.executing {
            let identity = state.executing_bundle_identity?;
            if identity.output_generation != output_generation || identity.crtc_id != crtc_id {
                return None;
            }
            return state.executing_primary.as_ref().map_or_else(
                || Some(PendingBundleSnapshot::Frozen(identity)),
                |primary| {
                    Some(PendingBundleSnapshot::MutablePreFreeze {
                        primary_transaction_id: primary.transaction_id,
                    })
                },
            );
        }
        let job = state.queued.as_ref()?;
        if job.output_epoch.get() != output_generation || job.crtc_id != crtc_id {
            return None;
        }
        if job.kind.is_primary()
            && matches!(job.primary, super::KmsPrimaryUpdate::Framebuffer { .. })
            && !job.presentation_mode().is_async()
            && job.fixed_target().is_some()
            && let Some(primary_transaction_id) = job.owners.primary_transaction_id()
        {
            return Some(PendingBundleSnapshot::MutablePreFreeze {
                primary_transaction_id,
            });
        }
        Some(PendingBundleSnapshot::Frozen(job.identity()))
    }

    pub(crate) fn new(result_fd: OwnedFd) -> Self {
        Self::with_property_deltas(result_fd, false)
    }
    pub(crate) fn with_property_deltas(result_fd: OwnedFd, enabled: bool) -> Self {
        let reservation_live = Arc::new(AtomicBool::new(false));
        Self {
            instance: WorkerInstance::new(),
            state: WorkerStateMutex::new(WorkerState {
                lifecycle: KmsWorkerLifecycle::Running,
                queued: None,
                reservation_live: Arc::clone(&reservation_live),
                reserved_direct_content_key: None,
                executing: false,
                executing_direct_content_key: None,
                executing_primary_transaction_id: None,
                executing_bundle_identity: None,
                executing_primary: None,
                executing_overlay: None,
                overlay_cursor_fusion_enabled: true,
                inflight: None,
                phase: KmsWorkerPhase::Idle,
                cursor_sidecar: CursorSidecarMailbox::default(),
                established_base: None,
                invalidated_predecessor: None,
                confirmed_presentation: None,
                color: Default::default(),
                confirmed_cursor: None,
                pending_cursor: None,
                confirmed_overlays: Default::default(),
                pending_overlays: Default::default(),
                confirmed_detaches: Default::default(),
                pending_detaches: Default::default(),
                property_deltas_enabled: enabled,
                primary_geometry_probe: None,
                primary_geometry_probe_executing: false,
            }),
            reservation_live,
            submit_gate: Mutex::new(()),
            vrr_owner_epoch: std::sync::OnceLock::new(),
            cursor_motion: Default::default(),
            cursor_preview: Default::default(),
            cursor_preview_window: Default::default(),
            work_wakeup: Condvar::new(),
            idle_worker: std::sync::OnceLock::new(),
            deadline_wakeup: Condvar::new(),
            deadline_cancel_fd: create_eventfd().ok(),
            results: Mutex::new(new_worker_event_batch()),
            fatal_jobs: Mutex::new(Vec::new()),
            result_fd,
            metrics: WorkerMetrics::default(),
            fatal_reason_code: AtomicU64::new(0),
            overlay_hint_pending: std::sync::atomic::AtomicBool::new(false),
            overlay_hints: Mutex::new(Default::default()),
            #[cfg(test)]
            dequeue_pause: Mutex::new(None),
            #[cfg(test)]
            collecting_pause: Mutex::new(None),
            #[cfg(test)]
            frozen_pause: Mutex::new(None),
            #[cfg(test)]
            post_submit_pause: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_established_presented_base(
        &self,
        revision: crate::native_output::presentation::plane::PlaneStateRevision,
        output_generation: u64,
        crtc_id: u32,
    ) {
        self.set_established_presented_base_for_output(
            oblivion_one::core::OutputId::from_raw(1)
                .expect("single native output identity is nonzero"),
            revision,
            output_generation,
            crtc_id,
        );
    }

    pub(crate) fn set_established_presented_base_for_output(
        &self,
        output_id: oblivion_one::core::OutputId,
        revision: crate::native_output::presentation::plane::PlaneStateRevision,
        output_generation: u64,
        crtc_id: u32,
    ) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        debug_assert!(state.inflight.is_none());
        if state.color.owns_color() { state.color.invalidate(); }
        if state.confirmed_presentation.is_some_and(|confirmed| {
            confirmed.bundle.output_id != output_id
                || confirmed.bundle.output_generation != output_generation
                || confirmed.bundle.crtc_id != crtc_id
        }) {
            self.invalidate_presentation_properties_locked(&mut state);
        }
        if state.queued.is_none() {
            state.established_base = Some(EstablishedKmsBase::Presented {
                revision,
                output_id,
                output_generation,
                crtc_id,
            });
        }
        drop(state);
        self.wake_work();
    }

    pub(crate) fn validation_base_disposition(
        state: &WorkerState,
        required: KmsValidationBase,
    ) -> ValidationBaseDisposition {
        super::dependency::PrecedenceGraph {
            established: state.established_base,
            executing: state.executing_bundle_identity,
            inflight: state.inflight.map(|inflight| inflight.bundle),
            invalidated: state.invalidated_predecessor,
        }.disposition(required)
    }

    #[cfg(test)]
    pub(crate) fn pause_after_dequeue_for_test(self: &Arc<Self>) -> Arc<DequeuePause> {
        let pause = Arc::new(DequeuePause::default());
        *self
            .dequeue_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
        pause
    }

    #[cfg(test)]
    pub(crate) fn take_dequeue_pause_for_test(&self) -> Option<Arc<DequeuePause>> {
        self.dequeue_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    #[cfg(test)]
    pub(crate) fn pause_collecting_for_test(self: &Arc<Self>) -> Arc<DequeuePause> {
        let pause = Arc::new(DequeuePause::default());
        *self
            .collecting_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
        pause
    }

    #[cfg(test)]
    pub(crate) fn take_collecting_pause_for_test(&self) -> Option<Arc<DequeuePause>> {
        self.collecting_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    #[cfg(test)]
    pub(crate) fn pause_frozen_for_test(self: &Arc<Self>) -> Arc<DequeuePause> {
        let pause = Arc::new(DequeuePause::default());
        *self
            .frozen_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
        pause
    }

    #[cfg(test)]
    pub(crate) fn take_frozen_pause_for_test(&self) -> Option<Arc<DequeuePause>> {
        self.frozen_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    #[cfg(test)]
    pub(crate) fn pause_after_submit_for_test(self: &Arc<Self>) -> Arc<DequeuePause> {
        let pause = Arc::new(DequeuePause::default());
        *self
            .post_submit_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&pause));
        pause
    }

    #[cfg(test)]
    pub(crate) fn take_post_submit_pause_for_test(&self) -> Option<Arc<DequeuePause>> {
        self.post_submit_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    #[cfg(test)]
    pub(crate) fn submit_gate_available_for_test(&self) -> bool {
        match self.submit_gate.try_lock() {
            Ok(guard) => {
                drop(guard);
                true
            }
            Err(TryLockError::Poisoned(poisoned)) => {
                drop(poisoned.into_inner());
                true
            }
            Err(TryLockError::WouldBlock) => false,
        }
    }

    pub(crate) fn offer_cursor_sidecar(
        &self,
        sidecar: CursorSidecar,
    ) -> Result<Option<CursorSidecar>, CursorSidecarOfferError> {
        self.offer_cursor_sidecar_for_overlay(sidecar, None)
    }

    pub(super) fn offer_cursor_sidecar_for_overlay(
        &self, sidecar: CursorSidecar, required_overlay: Option<KmsCommitBundleIdentity>,
    ) -> Result<Option<CursorSidecar>, CursorSidecarOfferError> {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                return Err(CursorSidecarOfferError {
                    sidecar: Box::new(sidecar),
                    reason: KmsWorkerAdmissionError::AdmissionContention,
                });
            }
        };
        let reason = match state.lifecycle {
            KmsWorkerLifecycle::Running => None,
            KmsWorkerLifecycle::Quiescing => Some(KmsWorkerAdmissionError::Quiescing),
            KmsWorkerLifecycle::ShutdownQuiescing | KmsWorkerLifecycle::ShutdownAbandoning => {
                Some(KmsWorkerAdmissionError::ShutdownQuiescing)
            }
            KmsWorkerLifecycle::Stopped => Some(KmsWorkerAdmissionError::Stopped),
            KmsWorkerLifecycle::Fatal => Some(KmsWorkerAdmissionError::Fatal),
        };
        if let Some(reason) = reason {
            return Err(CursorSidecarOfferError {
                sidecar: Box::new(sidecar),
                reason,
            });
        }
        if let Some(required) = required_overlay
            && (sidecar.coupling != super::CursorSidecarCoupling::Independent
                || Self::overlay_cursor_carrier_locked(&state).is_none_or(|carrier|
                    carrier.bundle_identity != required || carrier.target != sidecar.deadline
                    || carrier.validation_base != sidecar.validation_base)
                || state.cursor_sidecar.pending().is_some_and(|pending|
                    pending.coupling != super::CursorSidecarCoupling::Independent
                    || pending.validation_base != sidecar.validation_base
                    || pending.deadline != sidecar.deadline
                    || pending.transaction.output_id() != sidecar.transaction.output_id()))
        {
            return Err(CursorSidecarOfferError { sidecar: Box::new(sidecar), reason: KmsWorkerAdmissionError::QueueFull });
        }
        use super::cursor_sidecar::SidecarCoalescingDecision::*;
        let decision = state.cursor_sidecar.pending().map(|pending| pending.coalescing_decision(&sidecar));
        match decision {
            Some(PreserveRevision | PreserveDuplicate) => {
                let counter = if decision == Some(PreserveRevision) {
                    &self.metrics.cursor_coalescing_stale
                } else {
                    &self.metrics.cursor_coalescing_duplicates
                };
                counter.fetch_add(1, Ordering::Relaxed);
                return Err(CursorSidecarOfferError {
                    sidecar: Box::new(sidecar),
                    reason: KmsWorkerAdmissionError::DuplicateCandidate,
                });
            }
            Some(ReplaceCompatible) => {
                self.metrics.cursor_coalescing_compatible.fetch_add(1, Ordering::Relaxed);
            }
            Some(ReplaceDomain) => {
                self.metrics.cursor_coalescing_domain_changes.fetch_add(1, Ordering::Relaxed);
            }
            None => {}
        }
        let replaced = state.cursor_sidecar.offer(sidecar);
        self.metrics
            .cursor_sidecars_materialized
            .fetch_add(1, Ordering::Relaxed);
        if replaced.is_some() {
            self.metrics
                .cursor_sidecars_replaced
                .fetch_add(1, Ordering::Relaxed);
        }
        if state.executing
            && matches!(
                state.phase,
                KmsWorkerPhase::FrozenForValidation
                    | KmsWorkerPhase::TestOnly
                    | KmsWorkerPhase::SubmitIoctl
                    | KmsWorkerPhase::KernelInFlight
            )
        {
            self.metrics
                .cursor_sidecars_missed_freeze
                .fetch_add(1, Ordering::Relaxed);
        }
        debug_assert!(state.cursor_sidecar.len() <= 1);
        drop(state);
        self.wake_work();
        Ok(replaced)
    }

    pub(crate) fn direct_content_keys(
        &self,
    ) -> (
        Option<DirectScanoutCandidateKey>,
        Option<DirectScanoutCandidateKey>,
        Option<DirectScanoutCandidateKey>,
    ) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let queued = state
            .queued
            .as_ref()
            .and_then(|job| job.direct_primary_lease.as_ref().map(|lease| lease.key()));
        let executing = state.executing_direct_content_key;
        let inflight = state
            .inflight
            .and_then(|ownership| ownership.direct_content_key);
        (queued, executing, inflight)
    }

    /// Reserve an otherwise idle physical lane for a prospective cursor
    /// transaction. Unlike an idle observation followed by try_reserve,
    /// admission and the exclusivity check share the same state lock.
    pub(super) fn try_reserve_idle_cursor(
        self: &Arc<Self>,
    ) -> Result<KmsCommitAdmissionPermit, KmsWorkerAdmissionError> {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.metrics.admission_contention.fetch_add(1, Ordering::Relaxed);
                return Err(KmsWorkerAdmissionError::AdmissionContention);
            }
        };
        match state.lifecycle {
            KmsWorkerLifecycle::Running => {}
            KmsWorkerLifecycle::Quiescing => return Err(KmsWorkerAdmissionError::Quiescing),
            KmsWorkerLifecycle::ShutdownQuiescing | KmsWorkerLifecycle::ShutdownAbandoning =>
                return Err(KmsWorkerAdmissionError::ShutdownQuiescing),
            KmsWorkerLifecycle::Stopped => return Err(KmsWorkerAdmissionError::Stopped),
            KmsWorkerLifecycle::Fatal => return Err(KmsWorkerAdmissionError::Fatal),
        }
        if state.queued.is_some() || state.reserved_count() != 0 || state.executing
            || state.inflight.is_some() || state.phase != KmsWorkerPhase::Idle
            || state.cursor_sidecar.pending().is_some()
            || state.primary_geometry_probe.is_some() || state.primary_geometry_probe_executing
        {
            return Err(KmsWorkerAdmissionError::QueueFull);
        }
        state.reserve_slot(None);
        Ok(KmsCommitAdmissionPermit {
            shared: Arc::clone(self),
            active: true,
            direct_content_key: None,
        })
    }

    pub(crate) fn try_reserve(
        self: &Arc<Self>,
    ) -> Result<KmsCommitAdmissionPermit, KmsWorkerAdmissionError> {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.metrics
                    .admission_contention
                    .fetch_add(1, Ordering::Relaxed);
                return Err(KmsWorkerAdmissionError::AdmissionContention);
            }
        };
        match state.lifecycle {
            KmsWorkerLifecycle::Quiescing => return Err(KmsWorkerAdmissionError::Quiescing),
            KmsWorkerLifecycle::ShutdownQuiescing => {
                return Err(KmsWorkerAdmissionError::ShutdownQuiescing);
            }
            KmsWorkerLifecycle::ShutdownAbandoning => {
                return Err(KmsWorkerAdmissionError::ShutdownQuiescing);
            }
            KmsWorkerLifecycle::Stopped => return Err(KmsWorkerAdmissionError::Stopped),
            KmsWorkerLifecycle::Fatal => return Err(KmsWorkerAdmissionError::Fatal),
            KmsWorkerLifecycle::Running => {}
        }
        let occupied = state.queued_count()
            + state.reserved_count()
            + usize::from(state.executing)
            + usize::from(state.inflight.is_some());
        let active = usize::from(state.executing || state.inflight.is_some());
        let capacity = active.saturating_add(QUEUED_JOB_CAPACITY);
        if occupied >= capacity {
            self.metrics.queue_full.fetch_add(1, Ordering::Relaxed);
            return Err(KmsWorkerAdmissionError::QueueFull);
        }
        state.reserve_slot(None);
        Ok(KmsCommitAdmissionPermit {
            shared: Arc::clone(self),
            active: true,
            direct_content_key: None,
        })
    }

    pub(crate) fn try_reserve_direct(
        self: &Arc<Self>,
        candidate_key: DirectScanoutCandidateKey,
    ) -> Result<KmsCommitAdmissionPermit, KmsWorkerAdmissionError> {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.metrics
                    .admission_contention
                    .fetch_add(1, Ordering::Relaxed);
                return Err(KmsWorkerAdmissionError::AdmissionContention);
            }
        };
        match state.lifecycle {
            KmsWorkerLifecycle::Quiescing => return Err(KmsWorkerAdmissionError::Quiescing),
            KmsWorkerLifecycle::ShutdownQuiescing => {
                return Err(KmsWorkerAdmissionError::ShutdownQuiescing);
            }
            KmsWorkerLifecycle::ShutdownAbandoning => {
                return Err(KmsWorkerAdmissionError::ShutdownQuiescing);
            }
            KmsWorkerLifecycle::Stopped => return Err(KmsWorkerAdmissionError::Stopped),
            KmsWorkerLifecycle::Fatal => return Err(KmsWorkerAdmissionError::Fatal),
            KmsWorkerLifecycle::Running => {}
        }
        if state.queued.as_ref().is_some_and(|job| {
            job.direct_primary_lease
                .as_ref()
                .is_some_and(|lease| lease.key() == candidate_key)
        }) || state.executing_direct_content_key == Some(candidate_key)
            || state
                .inflight
                .is_some_and(|ownership| ownership.direct_content_key == Some(candidate_key))
            || (state.reserved_count() != 0 && state.reserved_direct_content_key == Some(candidate_key))
        {
            return Err(KmsWorkerAdmissionError::DuplicateCandidate);
        }
        let occupied = state.queued_count()
            + state.reserved_count()
            + usize::from(state.executing)
            + usize::from(state.inflight.is_some());
        let active = usize::from(state.executing || state.inflight.is_some());
        let capacity = active.saturating_add(QUEUED_JOB_CAPACITY);
        if occupied >= capacity {
            self.metrics.queue_full.fetch_add(1, Ordering::Relaxed);
            return Err(KmsWorkerAdmissionError::QueueFull);
        }
        state.reserve_slot(Some(candidate_key));
        Ok(KmsCommitAdmissionPermit {
            shared: Arc::clone(self),
            active: true,
            direct_content_key: Some(candidate_key),
        })
    }

    /// The idle worker uses a sticky park token, unlike a condvar notification
    /// sent without the state mutex. Pageflip waits retain their condvar.
    pub(super) fn wake_work(&self) {
        if let Some(worker) = self.idle_worker.get() {
            worker.unpark();
        }
        self.work_wakeup.notify_all();
    }

    pub(crate) fn request_quiesce(&self) {
        self.cursor_motion.revoke();
        self.cursor_preview.revoke();
        self.cursor_preview_window.revoke();
        let started = Instant::now();
        let _submit_gate = self
            .submit_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(state.lifecycle, KmsWorkerLifecycle::Running) {
            self.state.close_publication(&mut state, KmsWorkerLifecycle::Quiescing);
            state.lifecycle = KmsWorkerLifecycle::Quiescing;
        }
        self.wake_work();
        self.deadline_wakeup.notify_all();
        if let Some(fd) = &self.deadline_cancel_fd {
            let _ = notify_eventfd(fd);
        }
        self.metrics.quiesce_count.fetch_add(1, Ordering::Relaxed);
        self.metrics.quiesce_ns_total.fetch_add(
            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    pub(crate) fn begin_shutdown_quiesce(
        &self,
    ) -> Result<KmsWorkerShutdownSnapshot, KmsWorkerAdmissionError> {
        self.cursor_motion.revoke();
        self.cursor_preview.revoke();
        self.cursor_preview_window.revoke();
        let started = Instant::now();
        // Serializing admission-stop with the submit boundary means that once
        // this method acquires the gate, every successful ioctl that returned
        // before that acquisition has already published its exact
        // WorkerInFlight identity. The gate remains distinct from the queue
        // mutex and covers only submit plus that ownership publication.
        let _submit_gate = self
            .submit_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.lifecycle {
            KmsWorkerLifecycle::Fatal => return Err(KmsWorkerAdmissionError::Fatal),
            KmsWorkerLifecycle::Stopped => return Err(KmsWorkerAdmissionError::Stopped),
            KmsWorkerLifecycle::Running | KmsWorkerLifecycle::Quiescing => {
                self.state.close_publication(&mut state, KmsWorkerLifecycle::ShutdownQuiescing);
                state.lifecycle = KmsWorkerLifecycle::ShutdownQuiescing;
            }
            KmsWorkerLifecycle::ShutdownQuiescing | KmsWorkerLifecycle::ShutdownAbandoning => {}
        }
        let queued_job = state.queued.take();
        let pending_sidecar = state.cursor_sidecar.take();
        if queued_job.is_some() {
            self.metrics
                .shutdown_queued_jobs_returned
                .fetch_add(1, Ordering::Relaxed);
        }
        let inflight = state.inflight;
        drop(state);
        self.wake_work();
        self.deadline_wakeup.notify_all();
        if let Some(fd) = &self.deadline_cancel_fd {
            let _ = notify_eventfd(fd);
        }
        self.metrics
            .shutdown_admission_stops
            .fetch_add(1, Ordering::Relaxed);
        self.metrics.quiesce_count.fetch_add(1, Ordering::Relaxed);
        self.metrics.quiesce_ns_total.fetch_add(
            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        Ok(KmsWorkerShutdownSnapshot {
            queued_job,
            inflight,
            pending_sidecar,
        })
    }

    pub(crate) fn force_shutdown_abandon(
        &self,
    ) -> Result<KmsWorkerForcedShutdown, KmsWorkerAdmissionError> {
        let started = Instant::now();
        // The submit gate makes the forced transition wait for an ioctl that
        // is already executing or publishing ownership. Once it is acquired,
        // no later ioctl can begin before the exact in-flight identity is
        // detached and the worker is woken.
        let _submit_gate = self
            .submit_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(state.lifecycle, KmsWorkerLifecycle::Fatal) {
            return Err(KmsWorkerAdmissionError::Fatal);
        }
        if matches!(state.lifecycle, KmsWorkerLifecycle::Stopped) {
            return Ok(KmsWorkerForcedShutdown {
                queued_job: None,
                inflight: None,
                pending_sidecar: state.cursor_sidecar.take(),
                disposition: KmsWorkerForcedShutdownDisposition::AlreadyStopped,
            });
        }
        let disposition = match state.lifecycle {
            KmsWorkerLifecycle::ShutdownQuiescing => {
                if state.inflight.is_some() {
                    KmsWorkerForcedShutdownDisposition::InFlightAbandoned
                } else {
                    KmsWorkerForcedShutdownDisposition::CompletedAfterTimeout
                }
            }
            KmsWorkerLifecycle::ShutdownAbandoning => {
                KmsWorkerForcedShutdownDisposition::AlreadyAbandoned
            }
            _ => return Err(KmsWorkerAdmissionError::Quiescing),
        };
        self.state.close_publication(&mut state, KmsWorkerLifecycle::ShutdownAbandoning);
        state.lifecycle = KmsWorkerLifecycle::ShutdownAbandoning;
        let queued_job = state.queued.take();
        let pending_sidecar = state.cursor_sidecar.take();
        let inflight = state.inflight.take();
        drop(state);
        self.wake_work();
        self.deadline_wakeup.notify_all();
        if let Some(fd) = &self.deadline_cancel_fd {
            let _ = notify_eventfd(fd);
        }
        if inflight.is_some() {
            self.metrics
                .shutdown_inflight_abandons
                .fetch_add(1, Ordering::Relaxed);
        }
        self.metrics.quiesce_count.fetch_add(1, Ordering::Relaxed);
        self.metrics.quiesce_ns_total.fetch_add(
            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        Ok(KmsWorkerForcedShutdown {
            queued_job,
            inflight,
            pending_sidecar,
            disposition,
        })
    }
}

#[derive(Debug)]
pub(crate) struct KmsCommitAdmissionPermit {
    pub(crate) shared: Arc<WorkerShared>,
    active: bool,
    direct_content_key: Option<DirectScanoutCandidateKey>,
}

impl KmsCommitAdmissionPermit {
    /// Input-thread admission is strictly nonblocking. On any rejection
    /// retain the original job and reservation for reactor-side cancellation.
    pub(super) fn try_enqueue_deferred(&mut self, job: KmsCommitJob) -> Result<(), KmsCommitJob> {
        if !self.active || self.direct_content_key.is_some() || !job.owners.deferred_cursor()
            || job.validate_executable_contract().and_then(|_| job.validate_unsubmitted_direct_fence()).is_err()
        {
            return Err(job);
        }
        let mut state = match self.shared.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.shared.metrics.admission_contention.fetch_add(1, Ordering::Relaxed);
                return Err(job);
            }
        };
        if !matches!(state.lifecycle, KmsWorkerLifecycle::Running)
            || state.reserved_count() != 1 || state.queued.is_some() || state.executing
            || state.inflight.is_some() || state.phase != KmsWorkerPhase::Idle
            || state.cursor_sidecar.pending().is_some()
            || state.primary_geometry_probe.is_some() || state.primary_geometry_probe_executing
        {
            return Err(job);
        }
        state.establish_job_base(&job);
        self.active=false;
        state.publish_reserved_job(job);
        self.shared.reservation_live.store(false, Ordering::Release);
        self.shared.metrics.jobs_enqueued.fetch_add(1,Ordering::Relaxed);
        drop(state);
        self.shared.wake_work();
        Ok(())
    }

    pub(crate) fn enqueue(self, job: KmsCommitJob) -> Result<(), Box<KmsCommitEnqueueError>> {
        self.enqueue_with_policy(job, true)
    }

    /// Only for callers that can roll back an unsubmitted transaction and
    /// restore all obligations on transient admission contention.
    pub(crate) fn enqueue_opportunistic(self, job: KmsCommitJob) -> Result<(), Box<KmsCommitEnqueueError>> {
        self.enqueue_with_policy(job, false)
    }

    fn enqueue_with_policy(mut self, job: KmsCommitJob, allow_deferred_publication: bool) -> Result<(), Box<KmsCommitEnqueueError>> {
        if let Err(reason) = job.validate_executable_contract()
            .and_then(|_| job.validate_unsubmitted_direct_fence())
        {
            return Err(Box::new(KmsCommitEnqueueError {
                job,
                failure: KmsCommitEnqueueFailure::InvalidPayload(reason),
            }));
        }

        // Preserve transaction ownership on contention; measure only the slow path.
        let mut state = match self.shared.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) if !allow_deferred_publication => {
                self.shared.metrics.admission_contention.fetch_add(1, Ordering::Relaxed);
                return Err(Box::new(KmsCommitEnqueueError {
                    job,
                    failure: KmsCommitEnqueueFailure::Admission(KmsWorkerAdmissionError::AdmissionContention),
                }));
            }
            Err(TryLockError::WouldBlock) => {
                let started = Instant::now();
                self.shared.metrics.admission_contention.fetch_add(1, Ordering::Relaxed);
                // Keep the same reservation live until the next state owner
                // imports the job. Do not touch the flag after publication:
                // the consumer can already have granted a subsequent permit.
                self.active = false;
                match self.shared.state.defer(job) {
                    Ok(()) => {
                        self.shared.metrics.jobs_enqueued.fetch_add(1, Ordering::Relaxed);
                        self.shared.metrics.timing.record_deferred_publish(
                            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                        );
                        self.shared.wake_work();
                        return Ok(());
                    }
                    Err((job, reason)) => {
                        self.shared.reservation_live.store(false, Ordering::Release);
                        return Err(Box::new(KmsCommitEnqueueError {
                            job,
                            failure: KmsCommitEnqueueFailure::Admission(reason),
                        }));
                    }
                }
            }
        };
        self.active = false;
        self.shared.reservation_live.store(false, Ordering::Release);
        state.reserved_direct_content_key = None;
        if !matches!(state.lifecycle, KmsWorkerLifecycle::Running)
            || state.queued_count() >= QUEUED_JOB_CAPACITY
        {
            let reason = match state.lifecycle {
                KmsWorkerLifecycle::Quiescing => KmsWorkerAdmissionError::Quiescing,
                KmsWorkerLifecycle::ShutdownQuiescing => KmsWorkerAdmissionError::ShutdownQuiescing,
                KmsWorkerLifecycle::ShutdownAbandoning => {
                    KmsWorkerAdmissionError::ShutdownQuiescing
                }
                KmsWorkerLifecycle::Stopped => KmsWorkerAdmissionError::Stopped,
                KmsWorkerLifecycle::Fatal => KmsWorkerAdmissionError::Fatal,
                KmsWorkerLifecycle::Running => KmsWorkerAdmissionError::QueueFull,
            };
            return Err(Box::new(KmsCommitEnqueueError {
                job,
                failure: KmsCommitEnqueueFailure::Admission(reason),
            }));
        }
        // Optional overlay work may have spent its lead while acquiring
        // scene/ledger ownership. Recheck at the actual publication edge,
        // before establishing any predecessor or moving the job into KMS.
        // Ordinary primaries and cursor freshness service retain their
        // existing best-effort late-submit contract.
        if !allow_deferred_publication
            && matches!(job.kind, crate::native_output::runtime::AtomicCommitKind::OverlayDelta { .. })
        {
            let now = super::thread::monotonic_now_ns();
            if self.shared.metrics.timing.optional_overlay_blocked_at(job.output_epoch.get(), now) {
                self.shared.metrics.deadline_congestion_blocks.fetch_add(1, Ordering::Relaxed);
                return Err(Box::new(KmsCommitEnqueueError {
                    job, failure: KmsCommitEnqueueFailure::Admission(KmsWorkerAdmissionError::DriverCongestion),
                }));
            }
            let current_budget = self.shared.metrics.timing.optional_dispatch_budget_ns(
                super::KmsServiceClass::OverlayDelta, job.output_epoch.get());
            let fits = job.fixed_target().zip(job.fixed_submit_window()).is_some_and(|(target, window)|
                target.is_binding() && super::dependency::fixed_admission_fits(target, window, now, current_budget));
            if !fits {
                self.shared.metrics.deadline_publication_blocks.fetch_add(1, Ordering::Relaxed);
                return Err(Box::new(KmsCommitEnqueueError {
                    job, failure: KmsCommitEnqueueFailure::Admission(KmsWorkerAdmissionError::DeadlineBudget),
                }));
            }
        }
        state.establish_job_base(&job);
        state.publish_reserved_job(job);
        self.shared
            .metrics
            .jobs_enqueued
            .fetch_add(1, Ordering::Relaxed);
        drop(state);
        self.shared.wake_work();
        Ok(())
    }
}

impl Drop for KmsCommitAdmissionPermit {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        // No work becomes runnable merely by releasing an unused permit.
        // Admission reads this flag under the state mutex, and only the
        // permit owner can clear it. Stale candidate metadata is ignored
        // when the flag is false and overwritten by the next reservation.
        self.active = false;
        self.shared.reservation_live.store(false, Ordering::Release);
    }
}

pub(crate) fn create_eventfd() -> std::io::Result<OwnedFd> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        // SAFETY: eventfd returned a new owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

pub(crate) fn notify_eventfd(fd: &OwnedFd) -> std::io::Result<()> {
    let value = 1u64;
    loop {
        let result = unsafe {
            libc::write(
                fd.as_raw_fd(),
                (&value as *const u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        if result == std::mem::size_of::<u64>() as isize {
            return Ok(());
        }
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if error.kind() == std::io::ErrorKind::WouldBlock {
                return Err(error);
            }
            return Err(error);
        }
        return Err(std::io::Error::other("short eventfd notification write"));
    }
}

pub(crate) fn drain_eventfd(fd: &OwnedFd) -> std::io::Result<()> {
    loop {
        let mut value = 0u64;
        let result = unsafe {
            libc::read(
                fd.as_raw_fd(),
                (&mut value as *mut u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        if result == std::mem::size_of::<u64>() as isize {
            // Non-semaphore eventfd drains its counter in one read. Any new
            // notification remains readable by the level-triggered reactor.
            return Ok(());
        }
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if error.kind() == std::io::ErrorKind::WouldBlock {
                return Ok(());
            }
            return Err(error);
        }
        return Err(std::io::Error::other("short eventfd read"));
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    use crate::native_output::runtime::AtomicCommitKind;

    fn composited_job(token: u64, frame_id: u64) -> KmsCommitJob {
        let mut job = crate::native_output::kms_worker::tests::test_job(token);
        job.kind = AtomicCommitKind::CompositedPrimary {
            transaction_id: job.transaction_id,
            frame_id,
            framebuffer_id: 42,
        };
        job
    }

    #[test]
    fn hol_admission_observes_contention_and_every_exclusive_owner() {
        use IndependentLaneBlocker::*;
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        assert!(shared.independent_lane_available(false, true));
        let permit = shared.try_reserve().unwrap();
        assert!(!shared.independent_lane_available(false, true));
        drop(permit);
        let mut state = shared.state.lock().unwrap();
        // Must return while this thread still owns the mutex.
        assert!(!shared.independent_lane_available(false, true));
        state.queued = Some(composited_job(9100, 19100));
        assert_eq!(WorkerShared::independent_lane_blocker(&state, false), Some(Queued));
        state.queued = None;
        state.executing = true;
        assert_eq!(WorkerShared::independent_lane_blocker(&state, false), Some(Executing));
        state.executing = false;
        state.primary_geometry_probe_executing = true;
        assert_eq!(WorkerShared::independent_lane_blocker(&state, false), Some(Probe));
        state.primary_geometry_probe_executing = false;
        state.lifecycle = KmsWorkerLifecycle::Quiescing;
        assert_eq!(WorkerShared::independent_lane_blocker(&state, false), Some(Lifecycle));
        drop(state);
        let metrics = shared.metrics.snapshot();
        assert_eq!(metrics.hol_blockers[Contended as usize], 1);
        assert_eq!(metrics.hol_blockers[Reservation as usize], 1);
        assert!(!shared.independent_lane_available(false, true));
    }

    #[test]
    fn late_contended_successor_cannot_resurrect_invalidated_predecessor() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let predecessor = composited_job(9101, 19101).identity();
        let mut successor = composited_job(9102, 19102);
        successor.validation_base = KmsValidationBase::Predecessor(predecessor);
        let permit = shared.try_reserve().unwrap();
        let mut state = shared.state.lock().unwrap();
        state.established_base = Some(EstablishedKmsBase::Bundle(predecessor));
        state.invalidated_predecessor = Some(predecessor);
        permit.enqueue(successor).unwrap();
        drop(state);
        let state = shared.state.lock().unwrap();
        assert_eq!(state.queued_count(), 1);
        assert_eq!(WorkerShared::validation_base_disposition(&state, state.queued.as_ref().unwrap().validation_base),
            ValidationBaseDisposition::Invalidated);
    }

    #[test]
    fn orphan_dependency_never_waits_on_itself_or_an_unrelated_primary() {
        let shared = WorkerShared::new(create_eventfd().unwrap());
        let mut state = shared.state.lock().unwrap();
        let required = composited_job(900, 1900).identity();
        let mut orphan = composited_job(901, 1901);
        orphan.validation_base = KmsValidationBase::Predecessor(required);
        state.queued = Some(orphan);
        assert_eq!(WorkerShared::validation_base_disposition(&state, KmsValidationBase::Predecessor(required)), ValidationBaseDisposition::Invalidated);
        state.executing_bundle_identity = Some(composited_job(902, 1902).identity());
        assert_eq!(WorkerShared::validation_base_disposition(&state, KmsValidationBase::Predecessor(required)), ValidationBaseDisposition::Invalidated);
        state.executing_bundle_identity = Some(required);
        assert_eq!(WorkerShared::validation_base_disposition(&state, KmsValidationBase::Predecessor(required)), ValidationBaseDisposition::Wait);
    }

    #[test]
    fn geometry_delta_requires_exact_confirmed_assignment_and_epoch() {
        use oblivion_one::native::kms::AtomicPlaneGeometry;
        use oblivion_one::compositor::{DrmContentType, OutputPresentationMode};
        let mut job = composited_job(904, 1904);
        job.test_policy = super::super::KmsCommitTestPolicy::from_primary(super::super::KmsTestOnlyPolicy::Skip);
        let geometry = AtomicPlaneGeometry::fullscreen(1920,1080).unwrap();
        job.primary_geometry = Some(geometry);
        let proof = ConfirmedPresentationProperties {
            bundle: job.identity(),
            values: (OutputPresentationMode::Vsync,DrmContentType::Graphics),
            primary_geometry: Some(geometry),
        };
        assert_eq!(proof.geometry_for_job(&job),Some(geometry));
        job.primary_geometry = Some(AtomicPlaneGeometry::fullscreen(1280,720).unwrap());
        assert_eq!(proof.geometry_for_job(&job),None);
        job.primary_geometry = None;
        assert_eq!(proof.geometry_for_job(&job),None);
        job.primary_geometry = Some(geometry);
        job.test_policy.primary = super::super::KmsTestOnlyPolicy::Required;
        assert_eq!(proof.geometry_for_job(&job),None);
        job.test_policy.primary = super::super::KmsTestOnlyPolicy::Skip;
        job.output_epoch = job.output_epoch.next();
        assert_eq!(proof.geometry_for_job(&job),None);
    }

    #[test]
    fn presentation_property_proof_is_scoped_and_never_bypasses_required_test() {
        use oblivion_one::compositor::{DrmContentType, OutputPresentationMode};
        let mut job = composited_job(904, 1904);
        job.test_policy =
            super::super::KmsCommitTestPolicy::from_primary(super::super::KmsTestOnlyPolicy::Skip);
        let values = (OutputPresentationMode::Vsync, DrmContentType::Graphics);
        let proof = ConfirmedPresentationProperties {
            primary_geometry: None,
            bundle: job.identity(),
            values,
        };
        assert_eq!(proof.for_job(&job), Some(values));
        job.test_policy.primary = super::super::KmsTestOnlyPolicy::Required;
        assert_eq!(proof.for_job(&job), None);
        job.test_policy.primary = super::super::KmsTestOnlyPolicy::Skip;
        job.test_policy.cursor = super::super::KmsTestOnlyPolicy::Required;
        assert_eq!(proof.for_job(&job), None);
        job.test_policy.cursor = super::super::KmsTestOnlyPolicy::Skip;
        job.crtc_id += 1;
        assert_eq!(proof.for_job(&job), None);
        job.crtc_id -= 1;
        job.output_epoch = job.output_epoch.next();
        assert_eq!(proof.for_job(&job), None);
        let shared = WorkerShared::new(create_eventfd().unwrap());
        shared.state.lock().unwrap().confirmed_presentation = Some(proof);
        let revision = crate::native_output::presentation::plane::PlaneStateRevision::new(
            std::num::NonZeroU64::MIN,
        );
        shared.set_established_presented_base_for_output(
            job.output_id,
            revision,
            job.output_epoch.get(),
            job.crtc_id,
        );
        assert!(
            shared
                .state
                .lock()
                .unwrap()
                .confirmed_presentation
                .is_none()
        );
    }

    #[test]
    fn dropping_unused_permit_does_not_wait_for_worker_state() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let permit = shared.try_reserve().unwrap();
        let state = shared.state.lock().unwrap();
        assert_eq!(state.reserved_count(), 1);
        drop(permit);
        assert_eq!(state.reserved_count(), 0);
        drop(state);
        let next = shared.try_reserve().unwrap();
        next.enqueue(composited_job(890, 1890)).unwrap();
        let state = shared.state.lock().unwrap();
        assert_eq!(state.reserved_count(), 0);
        assert_eq!(state.queued_count(), 1);
    }

    #[test]
    fn concurrent_reservation_saturation_keeps_one_physical_credit() {
        use std::sync::{Barrier, atomic::AtomicUsize};
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        const THREADS: usize = 8;
        const ROUNDS: usize = 64;
        let start = Barrier::new(THREADS);
        let admitted = Barrier::new(THREADS);
        let released = Barrier::new(THREADS);
        let successes = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    for _ in 0..ROUNDS {
                        start.wait();
                        let permit = match shared.try_reserve() {
                            Ok(permit) => {
                                successes.fetch_add(1, Ordering::Relaxed);
                                Some(permit)
                            }
                            Err(KmsWorkerAdmissionError::AdmissionContention | KmsWorkerAdmissionError::QueueFull) => None,
                            Err(error) => panic!("unexpected admission failure: {error:?}"),
                        };
                        // No winner may release until every contender has tried.
                        admitted.wait();
                        drop(permit);
                        released.wait();
                    }
                });
            }
        });
        assert_eq!(successes.load(Ordering::Relaxed), ROUNDS);
        let permit = shared.try_reserve().expect("capacity restored after saturation");
        permit.enqueue(composited_job(892, 1892)).unwrap();
        assert!(matches!(shared.try_reserve(), Err(KmsWorkerAdmissionError::QueueFull)));
        let state = shared.state.lock().unwrap();
        assert_eq!(state.queued_count(), 1);
        assert_eq!(state.reserved_count(), 0);
    }

    #[test]
    fn contended_primary_publication_imports_same_owner_before_cancellation() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let job = composited_job(893, 1893);
        let identity = job.identity();
        let token = job.token;
        let transaction = job.transaction_id;
        let reservation = job.reservation;
        let permit = shared.try_reserve().unwrap();
        let state = shared.state.lock().unwrap();
        permit.enqueue(job).unwrap();
        assert_eq!(state.reserved_count(), 1);
        assert!(state.queued.is_none());
        drop(state);
        assert!(matches!(shared.try_reserve(), Err(KmsWorkerAdmissionError::QueueFull)));
        let KmsWorkerQueuedCancellation::Cancelled(job) = shared.cancel_queued_primary(token, transaction, 1, 7, reservation, 1893) else {
            panic!("deferred publication lost its cancellation identity");
        };
        assert_eq!(job.identity(), identity);
        assert!(shared.try_reserve().is_ok());
    }

    #[test]
    fn shutdown_collects_deferred_publication_or_rejects_late_publisher() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let job = composited_job(894, 1894);
        let identity = job.identity();
        let permit = shared.try_reserve().unwrap();
        let state = shared.state.lock().unwrap();
        permit.enqueue(job).unwrap();
        drop(state);
        let shutdown = shared.begin_shutdown_quiesce().unwrap();
        assert_eq!(shutdown.queued_job.unwrap().identity(), identity);
        assert!(shared.state.lock().unwrap().queued.is_none());

        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let job = composited_job(895, 1895);
        let identity = job.identity();
        let permit = shared.try_reserve().unwrap();
        let mut state = shared.state.lock().unwrap();
        shared.state.close_publication(&mut state, KmsWorkerLifecycle::ShutdownQuiescing);
        state.lifecycle = KmsWorkerLifecycle::ShutdownQuiescing;
        let error = permit.enqueue(job).unwrap_err();
        assert_eq!(error.job.identity(), identity);
        assert_eq!(error.failure, KmsCommitEnqueueFailure::Admission(KmsWorkerAdmissionError::ShutdownQuiescing));
        assert!(state.queued.is_none());
        assert_eq!(state.reserved_count(), 0);
    }

    #[test]
    fn opportunistic_enqueue_contention_returns_exact_job_and_releases_permit() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let job = composited_job(889, 1889);
        let identity = job.identity();
        let permit = shared.try_reserve().unwrap();
        let state = shared.state.lock().unwrap();
        let error = permit.enqueue_opportunistic(job).unwrap_err();
        assert_eq!(error.failure, KmsCommitEnqueueFailure::Admission(KmsWorkerAdmissionError::AdmissionContention));
        assert_eq!(error.job.identity(), identity);
        assert_eq!(state.reserved_count(), 0);
        assert!(state.queued.is_none());
        drop(state);
        assert_eq!(shared.metrics.snapshot().admission_contention, 1);
        shared.try_reserve().unwrap().enqueue_opportunistic(error.job).unwrap();
        assert_eq!(shared.state.lock().unwrap().queued.as_ref().unwrap().identity(), identity);
    }

    #[test]
    fn idle_cursor_reservation_contention_is_accounted_without_leaking_capacity() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let state = shared.state.lock().unwrap();
        assert!(matches!(
            shared.try_reserve_idle_cursor(),
            Err(KmsWorkerAdmissionError::AdmissionContention)
        ));
        drop(state);
        assert_eq!(shared.metrics.snapshot().admission_contention, 1);
        let permit = shared.try_reserve_idle_cursor().unwrap();
        assert!(matches!(
            shared.try_reserve_idle_cursor(),
            Err(KmsWorkerAdmissionError::QueueFull)
        ));
        drop(permit);
        assert!(shared.try_reserve_idle_cursor().is_ok());
    }

    #[test]
    fn exact_queued_primary_cancellation_returns_job_and_restores_capacity() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let job = composited_job(901, 1901);
        let token = job.token;
        let transaction_id = job.transaction_id;
        let reservation = job.reservation;
        let permit = shared.try_reserve().unwrap();
        permit.enqueue(job).unwrap();

        let cancellation =
            shared.cancel_queued_primary(token, transaction_id, 1, 7, reservation, 1901);
        assert!(matches!(
            cancellation,
            KmsWorkerQueuedCancellation::Cancelled(_)
        ));

        let replacement = composited_job(902, 1902);
        shared.try_reserve().unwrap().enqueue(replacement).unwrap();
    }

    #[test]
    fn queued_primary_cancellation_rejects_wrong_identity_without_removing_owner() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let job = composited_job(903, 1903);
        let token = job.token;
        let transaction_id = job.transaction_id;
        let reservation = job.reservation;
        shared.try_reserve().unwrap().enqueue(job).unwrap();

        assert!(matches!(
            shared.cancel_queued_primary(token, transaction_id, 1, 7, reservation, 9999),
            KmsWorkerQueuedCancellation::IdentityMismatch
        ));
        assert!(matches!(
            shared.cancel_queued_primary(token, transaction_id, 1, 7, reservation, 1903),
            KmsWorkerQueuedCancellation::Cancelled(_)
        ));
    }
}

#[cfg(test)]
mod overlay_assignment_delta_tests {
    use super::*;
    use oblivion_one::native::kms::{AtomicOverlayUpdate, AtomicPlaneGeometry, FramebufferId, PlaneId};

    #[test]
    fn detach_evidence_requires_explicit_write_and_is_revoked_by_reattach() {
        use oblivion_one::native::kms::{AtomicOverlayUpdate, AtomicPlaneGeometry, FramebufferId, PlaneId};
        let detach = AtomicOverlayUpdate::Detach { plane_id: PlaneId::new(8).unwrap() };
        let attach = AtomicOverlayUpdate::Attach { plane_id: PlaneId::new(8).unwrap(),
            framebuffer: FramebufferId::new(42).unwrap(), geometry: AtomicPlaneGeometry::fullscreen(32, 32).unwrap() };
        assert!(next_confirmed_detaches(Default::default(), &[attach]).is_empty());
        let known = next_confirmed_detaches(Default::default(), &[detach]);
        assert_eq!(known.as_slice(), &[detach]);
        assert_eq!(next_confirmed_detaches(known.clone(), &[]), known);
        assert!(next_confirmed_detaches(known, &[attach]).is_empty());
    }

    #[test]
    fn confirmed_overlay_updates_preserve_unaffected_planes_and_remove_detaches() {
        let attach = |plane, framebuffer| AtomicOverlayUpdate::Attach {
            plane_id: PlaneId::new(plane).unwrap(),
            framebuffer: FramebufferId::new(framebuffer).unwrap(),
            geometry: AtomicPlaneGeometry::fullscreen(320, 240).unwrap(),
        };
        let a = attach(8, 70);
        let b = attach(9, 71);
        let c = attach(8, 72);
        let known = next_overlay_assignments(Default::default(), &[a, b]);
        assert_eq!(known.as_slice(), &[a, b]);
        let next = next_overlay_assignments(known.clone(), &[c]);
        assert_eq!(next.as_slice(), &[b, c]);
        let next = next_overlay_assignments(next, &[AtomicOverlayUpdate::Detach { plane_id: PlaneId::new(9).unwrap() }]);
        assert_eq!(next.as_slice(), &[c]);
        assert_eq!(next_overlay_assignments(known.clone(), &[]), known);
    }
}


// Four completions cover the usual submitted/sidecar/retry burst. Both
// alternating batches reserve before the first frame. Exceptional bursts
// may grow: ownership must never be dropped to enforce a capacity limit.
pub(crate) fn new_worker_event_batch() -> VecDeque<KmsWorkerEvent> {
    VecDeque::with_capacity(4)
}
