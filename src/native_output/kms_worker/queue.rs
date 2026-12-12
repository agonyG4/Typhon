//! Bounded admission and lossless result delivery for the Atomic submit worker.

use super::payload::KmsCommitPayloadError;
use super::{
    CursorSidecar, CursorSidecarMailbox, EstablishedKmsBase, KmsCommitBundleIdentity, KmsCommitJob,
    KmsValidationBase, KmsWorkerEvent, ValidationBaseDisposition, WorkerTimingMetrics,
    WorkerTimingSnapshot, validation_base_ready,
};
use crate::native_output::DirectScanoutCandidateKey;
use crate::native_output::presentation::transaction::FramePresentationReservation;
use oblivion_one::native::presentation_deadline::PresentationTarget;
use std::sync::mpsc::SyncSender;
use std::{
    collections::{HashSet, VecDeque},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        Arc, Condvar, Mutex, TryLockError,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

pub(crate) const QUEUED_JOB_CAPACITY: usize = 1;
#[derive(Debug, Default)]
pub(crate) struct WorkerMetrics {
    pub(crate) timing: WorkerTimingMetrics,
    pub(crate) jobs_enqueued: AtomicU64,
    pub(crate) jobs_submitted: AtomicU64,
    pub(crate) jobs_rejected: AtomicU64,
    pub(crate) queue_full: AtomicU64,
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
    pub(crate) cursor_sidecars_claimed: AtomicU64,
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
    pub(crate) cursor_sidecars_claimed: u64,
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
            cursor_sidecars_claimed: read!(cursor_sidecars_claimed),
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
    pub(crate) state: Mutex<WorkerState>,
    // Serializes shutdown admission with the complete submit ownership
    // transition: successful ioctl return through WorkerInFlight publication.
    pub(crate) submit_gate: Mutex<()>,
    pub(crate) vrr_owner_epoch: std::sync::OnceLock<Arc<AtomicU64>>,
    pub(super) cursor_motion: super::cursor_motion::CursorMotionMailbox,
    pub(super) cursor_preview: Arc<super::cursor_motion::CursorMotionMailbox>,
    pub(super) cursor_preview_window: Arc<super::motion_authority::MotionAuthority>,
    pub(crate) work_wakeup: Condvar,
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

#[derive(Debug)]
pub(crate) struct WorkerState {
    pub(crate) lifecycle: KmsWorkerLifecycle,
    pub(crate) queued: VecDeque<KmsCommitJob>,
    pub(crate) reserved: usize,
    pub(crate) reserved_direct_content_keys: HashSet<DirectScanoutCandidateKey>,
    pub(crate) executing: bool,
    pub(crate) executing_direct_content_key: Option<DirectScanoutCandidateKey>,
    pub(crate) executing_primary_transaction_id: Option<crate::native_output::OutputTransactionId>,
    pub(crate) executing_bundle_identity: Option<KmsCommitBundleIdentity>,
    pub(crate) executing_primary: Option<AttachablePrimary>,
    pub(crate) inflight: Option<WorkerInFlight>,
    pub(crate) phase: KmsWorkerPhase,
    pub(crate) cursor_sidecar: CursorSidecarMailbox,
    pub(crate) established_base: Option<EstablishedKmsBase>,
    pub(crate) confirmed_presentation: Option<ConfirmedPresentationProperties>,
    pub(crate) color: super::color_transport::ColorFlipLedger,
    // Only acknowledged hardware state may suppress an overlay property
    // write. Pending assignments remain private until the exact flip ACK.
    pub(crate) confirmed_cursor: Option<oblivion_one::native::kms::AtomicCursorVisualState>,
    pub(crate) pending_cursor: Option<oblivion_one::native::kms::AtomicCursorVisualState>,
    pub(crate) confirmed_overlays: ConfirmedOverlayAssignments,
    pub(crate) pending_overlays: ConfirmedOverlayAssignments,
    pub(crate) property_deltas_enabled: bool,
    pub(crate) primary_geometry_probe: Option<KmsPrimaryGeometryProbe>,
    pub(crate) primary_geometry_probe_executing: bool,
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
        if let Some(index) = state.queued.iter().position(|job| {
            job.kind.is_primary()
                && job.token == token
                && job.transaction_id == transaction_id
                && job.output_epoch.get() == output_generation
                && job.crtc_id == crtc_id
                && job.reservation == reservation
                && job.primary_frame_id() == Some(frame_id)
        }) {
            let job = state.queued.remove(index).expect("queued job index exists");
            drop(state);
            self.work_wakeup.notify_one();
            return KmsWorkerQueuedCancellation::Cancelled(Box::new(job));
        }
        if state.queued.iter().any(|job| {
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
        let queued = state.queued.front().and_then(|job| {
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
        let job = state.queued.front()?;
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
        Self {
            instance: WorkerInstance::new(),
            state: Mutex::new(WorkerState {
                lifecycle: KmsWorkerLifecycle::Running,
                queued: VecDeque::with_capacity(QUEUED_JOB_CAPACITY),
                reserved: 0,
                reserved_direct_content_keys: HashSet::new(),
                executing: false,
                executing_direct_content_key: None,
                executing_primary_transaction_id: None,
                executing_bundle_identity: None,
                executing_primary: None,
                inflight: None,
                phase: KmsWorkerPhase::Idle,
                cursor_sidecar: CursorSidecarMailbox::default(),
                established_base: None,
                confirmed_presentation: None,
                color: Default::default(),
                confirmed_cursor: None,
                pending_cursor: None,
                confirmed_overlays: Default::default(),
                pending_overlays: Default::default(),
                property_deltas_enabled: enabled,
                primary_geometry_probe: None,
                primary_geometry_probe_executing: false,
            }),
            submit_gate: Mutex::new(()),
            vrr_owner_epoch: std::sync::OnceLock::new(),
            cursor_motion: Default::default(),
            cursor_preview: Default::default(),
            cursor_preview_window: Default::default(),
            work_wakeup: Condvar::new(),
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
        if state.queued.is_empty() {
            state.established_base = Some(EstablishedKmsBase::Presented {
                revision,
                output_id,
                output_generation,
                crtc_id,
            });
        }
        drop(state);
        self.work_wakeup.notify_all();
    }

    pub(crate) fn validation_base_disposition(
        state: &WorkerState,
        required: KmsValidationBase,
    ) -> ValidationBaseDisposition {
        if let Some(established) = state.established_base {
            return validation_base_ready(established, required);
        }
        match required {
            KmsValidationBase::Presented { .. } => ValidationBaseDisposition::Ready,
            KmsValidationBase::Predecessor(required) => {
                if state
                    .inflight
                    .is_some_and(|inflight| inflight.bundle == required)
                    || state.executing_bundle_identity == Some(required)
                {
                    ValidationBaseDisposition::Wait
                } else {
                    ValidationBaseDisposition::Invalidated
                }
            }
        }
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
        // Coalesce only within the same presentation domain. A stale update
        // must not evict a newer cursor revision with the same obligations.
        if state.cursor_sidecar.pending().is_some_and(|pending| pending.supersedes(&sidecar)) {
            return Err(CursorSidecarOfferError {
                sidecar: Box::new(sidecar),
                reason: KmsWorkerAdmissionError::DuplicateCandidate,
            });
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
        self.work_wakeup.notify_all();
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
            .iter()
            .find_map(|job| job.direct_primary_lease.as_ref().map(|lease| lease.key()));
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
        if !state.queued.is_empty() || state.reserved != 0 || state.executing
            || state.inflight.is_some() || state.phase != KmsWorkerPhase::Idle
            || state.cursor_sidecar.pending().is_some()
            || state.primary_geometry_probe.is_some() || state.primary_geometry_probe_executing
        {
            return Err(KmsWorkerAdmissionError::QueueFull);
        }
        state.reserved += 1;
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
        let occupied = state.queued.len()
            + state.reserved
            + usize::from(state.executing)
            + usize::from(state.inflight.is_some());
        let active = usize::from(state.executing || state.inflight.is_some());
        let capacity = active.saturating_add(QUEUED_JOB_CAPACITY);
        if occupied >= capacity {
            self.metrics.queue_full.fetch_add(1, Ordering::Relaxed);
            return Err(KmsWorkerAdmissionError::QueueFull);
        }
        state.reserved += 1;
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
        if state.queued.iter().any(|job| {
            job.direct_primary_lease
                .as_ref()
                .is_some_and(|lease| lease.key() == candidate_key)
        }) || state.executing_direct_content_key == Some(candidate_key)
            || state
                .inflight
                .is_some_and(|ownership| ownership.direct_content_key == Some(candidate_key))
            || state.reserved_direct_content_keys.contains(&candidate_key)
        {
            return Err(KmsWorkerAdmissionError::DuplicateCandidate);
        }
        let occupied = state.queued.len()
            + state.reserved
            + usize::from(state.executing)
            + usize::from(state.inflight.is_some());
        let active = usize::from(state.executing || state.inflight.is_some());
        let capacity = active.saturating_add(QUEUED_JOB_CAPACITY);
        if occupied >= capacity {
            self.metrics.queue_full.fetch_add(1, Ordering::Relaxed);
            return Err(KmsWorkerAdmissionError::QueueFull);
        }
        state.reserved += 1;
        state.reserved_direct_content_keys.insert(candidate_key);
        Ok(KmsCommitAdmissionPermit {
            shared: Arc::clone(self),
            active: true,
            direct_content_key: Some(candidate_key),
        })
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
            state.lifecycle = KmsWorkerLifecycle::Quiescing;
        }
        self.work_wakeup.notify_all();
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
                state.lifecycle = KmsWorkerLifecycle::ShutdownQuiescing;
            }
            KmsWorkerLifecycle::ShutdownQuiescing | KmsWorkerLifecycle::ShutdownAbandoning => {}
        }
        let queued_job = state.queued.pop_front();
        let pending_sidecar = state.cursor_sidecar.take();
        if queued_job.is_some() {
            self.metrics
                .shutdown_queued_jobs_returned
                .fetch_add(1, Ordering::Relaxed);
        }
        let inflight = state.inflight;
        drop(state);
        self.work_wakeup.notify_all();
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
        state.lifecycle = KmsWorkerLifecycle::ShutdownAbandoning;
        let queued_job = state.queued.pop_front();
        let pending_sidecar = state.cursor_sidecar.take();
        let inflight = state.inflight.take();
        drop(state);
        self.work_wakeup.notify_all();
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
            || state.reserved != 1 || !state.queued.is_empty() || state.executing
            || state.inflight.is_some() || state.phase != KmsWorkerPhase::Idle
            || state.cursor_sidecar.pending().is_some()
            || state.primary_geometry_probe.is_some() || state.primary_geometry_probe_executing
        {
            return Err(job);
        }
        if state.established_base.is_none()
            && let KmsValidationBase::Presented {snapshot,output_id,output_generation,crtc_id} = job.validation_base
        {
            state.established_base = Some(EstablishedKmsBase::Presented {
                revision:snapshot.revision,output_id,output_generation,crtc_id,
            });
        }
        self.active=false;
        state.reserved-=1;
        state.queued.push_back(job);
        self.shared.metrics.jobs_enqueued.fetch_add(1,Ordering::Relaxed);
        drop(state);
        self.shared.work_wakeup.notify_one();
        Ok(())
    }

    pub(crate) fn enqueue(mut self, job: KmsCommitJob) -> Result<(), Box<KmsCommitEnqueueError>> {
        if let Err(reason) = job.validate_executable_contract()
            .and_then(|_| job.validate_unsubmitted_direct_fence())
        {
            return Err(Box::new(KmsCommitEnqueueError {
                job,
                failure: KmsCommitEnqueueFailure::InvalidPayload(reason),
            }));
        }

        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.active = false;
        state.reserved = state.reserved.saturating_sub(1);
        if let Some(key) = self.direct_content_key.take() {
            state.reserved_direct_content_keys.remove(&key);
        }
        if !matches!(state.lifecycle, KmsWorkerLifecycle::Running)
            || state.queued.len() >= QUEUED_JOB_CAPACITY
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
        if state.established_base.is_none()
            && let KmsValidationBase::Presented {
                snapshot,
                output_id,
                output_generation,
                crtc_id,
            } = job.validation_base
        {
            state.established_base = Some(EstablishedKmsBase::Presented {
                revision: snapshot.revision,
                output_id,
                output_generation,
                crtc_id,
            });
        }
        state.queued.push_back(job);
        self.shared
            .metrics
            .jobs_enqueued
            .fetch_add(1, Ordering::Relaxed);
        drop(state);
        self.shared.work_wakeup.notify_one();
        Ok(())
    }
}

impl Drop for KmsCommitAdmissionPermit {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.reserved = state.reserved.saturating_sub(1);
        if let Some(key) = self.direct_content_key.take() {
            state.reserved_direct_content_keys.remove(&key);
        }
        self.active = false;
        self.shared.work_wakeup.notify_one();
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
    fn orphan_dependency_never_waits_on_itself_or_an_unrelated_primary() {
        let shared = WorkerShared::new(create_eventfd().unwrap());
        let mut state = shared.state.lock().unwrap();
        let required = composited_job(900, 1900).identity();
        let mut orphan = composited_job(901, 1901);
        orphan.validation_base = KmsValidationBase::Predecessor(required);
        state.queued.push_back(orphan);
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
