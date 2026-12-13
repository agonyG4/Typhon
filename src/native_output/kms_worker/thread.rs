//! Atomic submit worker thread and lifecycle boundary.

use super::payload::{
    KmsCursorUpdate, KmsPrimaryUpdate, KmsSubmittedOwnership, KmsTestOnlyPolicy, KmsValidationBase,
    ValidationBaseDisposition,
};
#[cfg(test)]
use super::queue::DequeuePause;
use super::queue::{
    AttachablePrimary, AttachablePrimaryPhase, KmsPrimaryGeometryProbe, KmsWorkerFatalJob,
    KmsWorkerForcedShutdown, KmsWorkerLifecycle, KmsWorkerPhase, KmsWorkerQueuedCancellation,
    KmsWorkerShutdownSnapshot, WorkerInFlight, WorkerMetricsSnapshot, WorkerShared, create_eventfd,
    drain_eventfd, notify_eventfd,
};
use super::{
    CursorSidecar, CursorSidecarOfferError, CursorSidecarReturnReason, EstablishedKmsBase,
    KmsCommitAdmissionPermit, KmsCommitBundleIdentity, KmsCommitJob, KmsCursorOwner,
    KmsDispatchModels, KmsServiceClass, KmsWorkerAdmissionError,
};
use crate::native_output::{
    OutputTransactionId,
    presentation::{
        kms_timing::KmsPresentationTiming,
        transaction::{DirectScanoutCandidateKey, FramePresentationReservation},
    },
    runtime::AtomicCommitKind,
};
use oblivion_one::compositor::DrmContentType;
use oblivion_one::native::kms::{
    AtomicCommitSubmitter, AtomicKmsError, AtomicKmsErrorKind, AtomicOverlayUpdate, AtomicPlaneGeometry, FramebufferId,
    PageFlipToken,
};
use oblivion_one::native::presentation_deadline::{MonotonicTimestampNs, PresentationTargetReason};
use oblivion_one::native::scheduling_qos;
use std::{
    io,
    os::fd::{AsRawFd, OwnedFd},
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[path = "validation.rs"]
mod validation;
use validation::invalidate_queued_dependents;

const PAGEFLIP_TIMEOUT_NS: u64 = 1_000_000_000;

#[derive(Debug)]
pub(crate) struct KmsWorkerSubmission {
    pub(crate) out_fence: Option<OwnedFd>,
    pub(crate) omitted_properties: u8,
}

pub(crate) trait KmsCommitExecutor: Send + Sync {
    fn modern_color_contract(&self)->bool{false}

    fn property_deltas_enabled(&self) -> bool {
        false
    }
    /// Independent mutable DRM state which must remain stable for cached
    /// qualification. Simulated executors have no managed color state.
    fn overlay_test_color_revision(&self) -> Option<u64> { Some(0) }

    fn test_only(&self, _job: &KmsCommitJob) -> Result<(), KmsWorkerSubmitFailure> {
        Ok(())
    }

    // Default adapters preserve the behavior of simulated/test executors.
    fn test_with_prepared_overlays(
        &self, job: &KmsCommitJob, _overlays: &[AtomicOverlayUpdate],
    ) -> Result<(), KmsWorkerSubmitFailure> {
        self.test_only(job)
    }

    fn submit_with_prepared_overlays(
        &self, job: &KmsCommitJob,
        _overlays: &[AtomicOverlayUpdate],
        deltas_enabled: bool,
        confirmed: Option<(oblivion_one::compositor::OutputPresentationMode, DrmContentType)>,
        confirmed_overlays: &[AtomicOverlayUpdate],
        _confirmed_geometry: Option<AtomicPlaneGeometry>,
        _confirmed_cursor: Option<oblivion_one::native::kms::AtomicCursorVisualState>,
    ) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        if deltas_enabled {
            self.submit_with_confirmed_planes(job, confirmed, confirmed_overlays)
        } else {
            self.submit(job)
        }
    }

    fn test_primary_geometry(
        &self,
        _framebuffer: FramebufferId,
        _geometry: AtomicPlaneGeometry,
        _content_type: DrmContentType,
    ) -> Result<(), KmsWorkerSubmitFailure> {
        Err(KmsWorkerSubmitFailure::new(
            AtomicKmsErrorKind::Unsupported,
            "worker executor does not support primary geometry probes",
        ))
    }

    fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure>;
    fn submit_with_confirmed_planes(
        &self,
        job: &KmsCommitJob,
        confirmed: Option<(oblivion_one::compositor::OutputPresentationMode, DrmContentType)>,
        _overlays: &[oblivion_one::native::kms::AtomicOverlayUpdate],
    ) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        self.submit_with_confirmed_presentation(job, confirmed)
    }

    fn submit_with_confirmed_presentation(
        &self,
        job: &KmsCommitJob,
        _confirmed: Option<(
            oblivion_one::compositor::OutputPresentationMode,
            DrmContentType,
        )>,
    ) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        self.submit(job)
    }
}

#[derive(Debug)]
pub(crate) struct KmsWorkerSubmitFailure {
    pub(crate) error: AtomicKmsError,
}

impl KmsWorkerSubmitFailure {
    pub(crate) fn new(kind: AtomicKmsErrorKind, detail: impl Into<String>) -> Self {
        Self {
            error: AtomicKmsError::new(kind, detail),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsWorkerFatalReason {
    Panic,
    EventNotification,
}

#[derive(Debug)]
pub(crate) enum KmsWorkerEvent {
    Submitted {
        ownership: KmsSubmittedOwnership,
    },
    TestRejected {
        job: KmsCommitJob,
        error: AtomicKmsError,
    },
    SubmitRejected {
        job: KmsCommitJob,
        error: AtomicKmsError,
    },
    BusyDeferred {
        bundle: KmsCommitBundleIdentity,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
        retry: u8,
        retry_not_before_ns: u64,
    },
    BusyExhausted {
        job: KmsCommitJob,
        error: AtomicKmsError,
    },
    PageflipTimeout {
        bundle: KmsCommitBundleIdentity,
        transaction_id: OutputTransactionId,
        token: PageFlipToken,
        detected_at: u64,
    },
    Quiesced {
        returned_jobs: Vec<KmsCommitJob>,
        returned_sidecar: Option<CursorSidecar>,
    },
    CursorSidecarReturned {
        sidecar: CursorSidecar,
        reason: CursorSidecarReturnReason,
    },
    ValidationBaseInvalidated {
        job: KmsCommitJob,
        expected: KmsValidationBase,
        established: Option<Box<EstablishedKmsBase>>,
        reason: ValidationBaseInvalidationReason,
    },
    Fatal {
        reason: KmsWorkerFatalReason,
        uncertain_submit: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValidationBaseInvalidationReason {
    PredecessorTerminal,
    PresentedRevisionChanged,
    GenerationChanged,
    BundleMismatch,
    SpeculativeExpired,
    SpeculativeContextChanged,
    DeferredCursorExpired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsCommitWorkerStartError {
    ModernColorContractRequired,
    EventFd,
    Thread,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KmsWorkerAckError {
    NoInFlightCommit,
    OutputMismatch,
    TokenMismatch,
    TransactionMismatch,
    GenerationMismatch,
    BundleMismatch,
    CrtcMismatch,
}

#[derive(Debug)]
pub(crate) struct KmsCommitWorkerHandle {
    shared: Arc<WorkerShared>,
    join: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub(crate) struct KmsWorkerQuiesceHandle {
    shared: Arc<WorkerShared>,
}

impl KmsWorkerQuiesceHandle {
    pub(crate) fn request_quiesce(&self) {
        self.shared.request_quiesce();
    }
}

impl KmsCommitWorkerHandle {
    pub(crate) fn bind_vrr_owner_epoch(&self, epoch: Arc<std::sync::atomic::AtomicU64>) {
        // One compositor instance supplies the epoch for this output worker.
        self.shared.vrr_owner_epoch.get_or_init(|| epoch);
    }

    #[cfg(test)]
    pub(crate) fn with_queued_job_for_test(job: KmsCommitJob) -> Self {
        let result_fd = create_eventfd().expect("test KMS worker eventfd");
        let shared = Arc::new(WorkerShared::new(result_fd));
        shared
            .try_reserve()
            .expect("test KMS worker admission")
            .enqueue(job)
            .unwrap_or_else(|error| panic!("test KMS job was rejected: {error:?}"));
        Self {
            shared,
            join: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn notify_work_for_test(&self) {
        self.shared.wake_work();
    }

    #[cfg(test)]
    pub(crate) fn pause_after_submit_for_test(&self) -> Arc<DequeuePause> {
        self.shared.pause_after_submit_for_test()
    }

    #[cfg(test)]
    pub(crate) fn submit_gate_available_for_test(&self) -> bool {
        self.shared.submit_gate_available_for_test()
    }

    pub(crate) fn start(
        executor: Arc<dyn KmsCommitExecutor>,
    ) -> Result<Self, KmsCommitWorkerStartError> {
        let result_fd = create_eventfd().map_err(|_| KmsCommitWorkerStartError::EventFd)?;
        let shared = Arc::new(WorkerShared::with_property_deltas(
            result_fd,
            executor.property_deltas_enabled(),
        ));
        // Modern color plane-only overlays have a distinct qualification
        // contract and are not yet supported by that executor.
        shared.state.lock().unwrap_or_else(|p| p.into_inner()).overlay_cursor_fusion_enabled = !executor.modern_color_contract();
        let thread_shared = Arc::clone(&shared);
        let join = oblivion_one::native::scheduling_qos::spawn_role_thread(
            "typhon-kms-commit",
            oblivion_one::native::scheduling_qos::SchedulingThreadRole::KmsCommit,
            move || {
                let _ = thread_shared.idle_worker.set(std::thread::current());
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_worker(thread_shared.clone(), executor);
                }));
                if result.is_err() {
                    mark_fatal(&thread_shared, KmsWorkerFatalReason::Panic, true);
                }
            },
        )
        .map_err(|_| KmsCommitWorkerStartError::Thread)?;
        Ok(Self {
            shared,
            join: Mutex::new(Some(join)),
        })
    }
    pub(crate) fn start_atomic(
        submitter: AtomicCommitSubmitter,
    ) -> Result<Self, KmsCommitWorkerStartError> {
        if submitter.requires_modern_color_contract() {
            return Err(KmsCommitWorkerStartError::ModernColorContractRequired);
        }
        Self::start(Arc::new(AtomicKmsWorkerExecutor {
            submitter,
            cursor_deltas_rejected: std::sync::atomic::AtomicBool::new(false),
            property_deltas: std::env::var_os("TYPHON_KMS_PROPERTY_DELTAS")
                .is_none_or(|v| v == "1"),
        }))
    }

    #[cfg(test)]
    pub(crate) fn overlay_delta_state_for_test(&self) -> (Vec<oblivion_one::native::kms::AtomicOverlayUpdate>, Vec<oblivion_one::native::kms::AtomicOverlayUpdate>) {
        let state = self.shared.state.lock().unwrap();
        (state.confirmed_overlays.to_vec(), state.pending_overlays.to_vec())
    }

    pub(crate) fn disable_property_deltas(&self) {
        self.shared.disable_property_deltas();
    }

    pub(crate) fn quiesce_authority(&self) -> KmsWorkerQuiesceHandle {
        KmsWorkerQuiesceHandle {
            shared: Arc::clone(&self.shared),
        }
    }
    pub(crate) fn try_reserve_admission(
        &self,
        _kind: AtomicCommitKind,
    ) -> Result<KmsCommitAdmissionPermit, KmsWorkerAdmissionError> {
        self.shared.try_reserve()
    }
    pub(crate) fn try_reserve_idle_cursor(&self) -> Result<KmsCommitAdmissionPermit, KmsWorkerAdmissionError> {
        self.shared.try_reserve_idle_cursor()
    }

    pub(crate) fn try_reserve_admission_slot(
        &self,
    ) -> Result<KmsCommitAdmissionPermit, KmsWorkerAdmissionError> {
        self.shared.try_reserve()
    }

    /// Queues a diagnostic primary-plane TEST_ONLY request on the KMS worker
    /// only when its full submission state is idle. The returned receiver is
    /// polled by the reactor; it must not block on KMS progress.
    pub(crate) fn queue_primary_geometry_test_if_idle(
        &self,
        framebuffer: FramebufferId,
        geometry: AtomicPlaneGeometry,
        content_type: DrmContentType,
    ) -> Option<mpsc::Receiver<Result<(), AtomicKmsError>>> {
        let (response, result) = mpsc::sync_channel(1);
        let _submit_gate = match self.shared.submit_gate.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        let mut state = match self.shared.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        if !matches!(state.lifecycle, KmsWorkerLifecycle::Running)
            || state.queued.is_some()
            || state.reserved_count() != 0
            || state.executing
            || state.inflight.is_some()
            || state.phase != KmsWorkerPhase::Idle
            || state.cursor_sidecar.pending().is_some()
            || state.primary_geometry_probe.is_some()
            || state.primary_geometry_probe_executing
        {
            return None;
        }
        state.primary_geometry_probe = Some(KmsPrimaryGeometryProbe {
            framebuffer,
            geometry,
            content_type,
            response,
        });
        drop(state);
        drop(_submit_gate);
        self.shared.wake_work();
        Some(result)
    }
    pub(crate) fn cancel_queued_primary(
        &self,
        token: PageFlipToken,
        transaction_id: OutputTransactionId,
        output_generation: u64,
        crtc_id: u32,
        reservation: crate::native_output::presentation::transaction::FramePresentationReservation,
        frame_id: u64,
    ) -> KmsWorkerQueuedCancellation {
        self.shared.cancel_queued_primary(
            token,
            transaction_id,
            output_generation,
            crtc_id,
            reservation,
            frame_id,
        )
    }
    pub(crate) fn event_fd(&self) -> i32 {
        self.shared.result_fd.as_raw_fd()
    }

    pub(crate) fn fatal_reason(&self) -> Option<KmsWorkerFatalReason> {
        match self
            .shared
            .fatal_reason_code
            .load(std::sync::atomic::Ordering::Acquire)
        {
            1 => Some(KmsWorkerFatalReason::Panic),
            2 => Some(KmsWorkerFatalReason::EventNotification),
            _ => None,
        }
    }

    pub(crate) fn fatal_reason_name(&self) -> Option<&'static str> {
        self.fatal_reason().map(|reason| match reason {
            KmsWorkerFatalReason::Panic => "panic",
            KmsWorkerFatalReason::EventNotification => "event_notification",
        })
    }

    pub(crate) fn lifecycle_name(&self) -> &'static str {
        let state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.lifecycle {
            KmsWorkerLifecycle::Running => "running",
            KmsWorkerLifecycle::Quiescing => "quiescing",
            KmsWorkerLifecycle::ShutdownQuiescing => "shutdown_quiescing",
            KmsWorkerLifecycle::ShutdownAbandoning => "shutdown_abandoning",
            KmsWorkerLifecycle::Stopped => "stopped",
            KmsWorkerLifecycle::Fatal => "fatal",
        }
    }

    pub(crate) fn mark_admission_fatal(&self) {
        mark_fatal(&self.shared, KmsWorkerFatalReason::EventNotification, false);
    }

    pub(crate) fn admission_available(&self) -> bool {
        let state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !matches!(state.lifecycle, KmsWorkerLifecycle::Running) {
            return false;
        }
        let occupied = state.queued_count()
            + state.reserved_count()
            + usize::from(state.executing)
            + usize::from(state.inflight.is_some());
        let active = usize::from(state.executing || state.inflight.is_some());
        occupied < active.saturating_add(super::queue::QUEUED_JOB_CAPACITY)
    }

    pub(crate) fn direct_content_keys(
        &self,
    ) -> (
        Option<crate::native_output::DirectScanoutCandidateKey>,
        Option<crate::native_output::DirectScanoutCandidateKey>,
        Option<crate::native_output::DirectScanoutCandidateKey>,
    ) {
        self.shared.direct_content_keys()
    }

    #[cfg(test)]
    pub(crate) fn pause_after_dequeue_for_test(&self) -> Arc<DequeuePause> {
        self.shared.pause_after_dequeue_for_test()
    }

    #[cfg(test)]
    pub(crate) fn pause_collecting_sidecar_for_test(&self) -> Arc<DequeuePause> {
        self.shared.pause_collecting_for_test()
    }

    #[cfg(test)]
    pub(crate) fn pause_after_freeze_for_test(&self) -> Arc<DequeuePause> {
        self.shared.pause_frozen_for_test()
    }

    /// Invalidate speculative motion admission before mutating pointer semantics.
    pub(crate) fn revoke_cursor_motion(&self) {
        self.shared.cursor_motion.revoke();
    }

    pub(crate) fn invalidate_cursor_preview(&self) {
        self.shared.cursor_preview_window.revoke();
        self.shared.cursor_preview.revoke();
    }

    pub(crate) fn open_cursor_preview_window(&self) -> super::cursor_motion::CursorPreviewWindow {
        super::cursor_motion::CursorPreviewWindow::open(&self.shared.cursor_preview_window)
    }

    pub(crate) fn reserve_cursor_preview(&self, cursor: &crate::native_output::NativeAtomicCursor) -> super::CursorPreviewPublisher {
        use super::cursor_motion::{CursorMotionPublication, CursorPreviewPublisher};
        CursorPreviewPublisher::reserve(&self.shared.cursor_preview, CursorMotionPublication {
            output_id: cursor.output_id.get(), output_generation: cursor.generation,
            desired_epoch: cursor.desired_epoch(), revision: cursor.desired_revision(), state: *cursor.desired(),
        })
    }

    pub(crate) fn reconcile_cursor_preview(&self, cursor: Option<&crate::native_output::NativeAtomicCursor>) -> bool {
        use super::cursor_motion::{CursorMotionPublication, reconcile_preview};
        let Some(cursor) = cursor else { self.shared.cursor_preview.revoke(); return false; };
        let actual = CursorMotionPublication {
            output_id: cursor.output_id.get(), output_generation: cursor.generation,
            desired_epoch: cursor.desired_epoch(), revision: cursor.desired_revision(), state: *cursor.desired(),
        };
        reconcile_preview(&self.shared.cursor_preview, &self.shared.cursor_motion, actual)
    }

    /// Publish resolved motion only after the reactor applies pointer policy.
    pub(crate) fn publish_cursor_motion(&self, cursor: Option<&crate::native_output::NativeAtomicCursor>) {
        use super::cursor_motion::CursorMotionPublication;
        self.shared.cursor_motion.publish(cursor.filter(|cursor| cursor.desired().visible).map(|cursor| CursorMotionPublication {
            output_id: cursor.output_id.get(), output_generation: cursor.generation,
            desired_epoch: cursor.desired_epoch(),
            revision: cursor.desired_revision(), state: *cursor.desired(),
        }));
    }

    pub(crate) fn offer_cursor_sidecar(
        &self,
        sidecar: CursorSidecar,
    ) -> Result<Option<CursorSidecar>, CursorSidecarOfferError> {
        self.shared.offer_cursor_sidecar(sidecar)
    }

    pub(crate) fn offer_cursor_sidecar_for_overlay(
        &self, sidecar: CursorSidecar, required: KmsCommitBundleIdentity,
    ) -> Result<Option<CursorSidecar>, CursorSidecarOfferError> {
        self.shared.offer_cursor_sidecar_for_overlay(sidecar, Some(required))
    }

    pub(crate) fn overlay_cursor_carrier(&self) -> Option<AttachablePrimary> {
        let state = self.shared.state.try_lock().ok()?;
        WorkerShared::overlay_cursor_carrier_locked(&state)
    }

    pub(crate) fn pending_cursor_sidecar_id(
        &self,
    ) -> Option<crate::native_output::presentation::plane::CursorSidecarId> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .cursor_sidecar
            .pending()
            .map(|sidecar| sidecar.id)
    }

    pub(crate) fn try_reserve_direct_admission(
        &self,
        candidate_key: crate::native_output::DirectScanoutCandidateKey,
    ) -> Result<crate::native_output::kms_worker::KmsCommitAdmissionPermit, KmsWorkerAdmissionError>
    {
        self.shared.try_reserve_direct(candidate_key)
    }

    pub(crate) fn drain_eventfd(&self) -> io::Result<()> {
        drain_eventfd(&self.shared.result_fd)
    }

    /// The queue and its notification are drained as one operation. Producers
    /// cannot enqueue between clearing the eventfd and taking the batch.
    pub(crate) fn drain_notified_events(&self) -> io::Result<Vec<KmsWorkerEvent>> {
        let mut results = self
            .shared
            .results
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        drain_eventfd(&self.shared.result_fd)?;
        Ok(results.drain(..).collect())
    }

    /// Transfer an entire notification batch without copying or allocating.
    /// The eventfd and queue are still drained under the same mutex.
    pub(crate) fn drain_notified_events_into(
        &self,
        batch: &mut std::collections::VecDeque<KmsWorkerEvent>,
    ) -> io::Result<()> {
        if !batch.is_empty() {
            return Err(io::Error::other("KMS result batch must be empty before draining"));
        }
        let mut results = self.shared.results.lock().unwrap_or_else(|p| p.into_inner());
        drain_eventfd(&self.shared.result_fd)?;
        if !results.is_empty() {
            std::mem::swap(&mut *results, batch);
        }
        Ok(())
    }

    pub(crate) fn drain_events(&self) -> Vec<KmsWorkerEvent> {
        let mut results = self
            .shared
            .results
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        results.drain(..).collect()
    }

    /// Only called after joining a quiesced worker. Retains uncertain
    /// primary color ownership in the runtime's recovery quarantine.
    pub(crate) fn take_joined_color_pins(&self)->smallvec::SmallVec<[super::KmsColorProgram;2]>{
        self.shared.state.lock().unwrap_or_else(|p|p.into_inner()).color.take_unproven()
    }

    pub(crate) fn take_fatal_jobs(&self) -> Vec<KmsWorkerFatalJob> {
        std::mem::take(
            &mut *self
                .shared
                .fatal_jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    pub(crate) fn take_pending_cursor_sidecar(&self) -> Option<CursorSidecar> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .cursor_sidecar
            .take()
    }

    pub(crate) fn take_due_independent_cursor_sidecar(
        &self,
        output_id: oblivion_one::core::OutputId,
        output_generation: u64,
        crtc_id: u32,
        target: oblivion_one::native::presentation_deadline::PresentationTarget,
    ) -> Option<CursorSidecar> {
        let sidecar = {
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            // Do not steal an independent sidecar from a primary that can
            // still incorporate it at freeze. Check and take under one lock;
            // never extend a cursor deadline to a later refresh.
            let matching_primary = state.cursor_sidecar.pending().and_then(|sidecar| {
                (sidecar.deadline.clock_generation == target.clock_generation
                    && sidecar.deadline.presentation_time <= target.presentation_time
                    && sidecar.transaction.output_id() == output_id
                    && sidecar.transaction.output_generation() == output_generation
                    && sidecar.crtc_id == crtc_id
                    && sidecar.transaction.reservation()
                        == FramePresentationReservation::Fixed(sidecar.deadline))
                .then(|| WorkerShared::attachable_primary_matching(
                    &state,
                    output_generation,
                    crtc_id,
                    sidecar.deadline,
                    |primary| primary.bundle_identity.output_id == sidecar.transaction.output_id()
                        && primary.validation_base == sidecar.validation_base,
                ))
                .flatten()
                .map(|primary| (primary, sidecar))
            });
            let matching_overlay = state.cursor_sidecar.pending().is_some_and(|sidecar| {
                WorkerShared::overlay_cursor_carrier_locked(&state).is_some_and(|carrier|
                    sidecar.coupling == super::CursorSidecarCoupling::Independent
                    && carrier.bundle_identity.output_id == sidecar.transaction.output_id()
                    && carrier.output_generation == sidecar.transaction.output_generation()
                    && carrier.crtc_id == sidecar.crtc_id
                    && carrier.target == sidecar.deadline && carrier.validation_base == sidecar.validation_base)
            });
            if matching_overlay { return None; }
            if let Some((primary, sidecar)) = matching_primary {
                // An obsolete revision must not be promoted independently
                // ahead of a newer embedded cursor. Let freeze return it via
                // the normal terminal settlement path instead.
                if matches!(sidecar.coupling, super::CursorSidecarCoupling::Independent)
                    && primary
                        .cursor_revision
                        .is_none_or(|revision| sidecar.revision.strictly_newer_than(revision))
                {
                    self.shared
                        .metrics
                        .cursor_sidecar_promotion_deferrals
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                None
            } else {
                state
                    .cursor_sidecar
                    .take_independent_due(output_id, output_generation, crtc_id, target)
            }
        };
        if sidecar.is_some() {
            self.record_cursor_sidecar_promoted();
        }
        sidecar
    }

    /// An infrequent blocking CRTC-only transaction. Hold the same gate
    /// used by libseat revocation and submission, and exclude new job
    /// reservations for the duration. Never use this on the frame path.
    pub(crate) fn with_idle_control_boundary<T>(&self, operation:impl FnOnce()->T)->Option<T>{
        let _gate=self.shared.submit_gate.try_lock().ok()?;
        let state=self.shared.state.try_lock().ok()?;
        if !matches!(state.lifecycle,KmsWorkerLifecycle::Running)
            || state.queued.is_some() || state.reserved_count()!=0 || state.executing
            || state.inflight.is_some() || state.phase!=KmsWorkerPhase::Idle
            || state.cursor_sidecar.pending().is_some()
            || state.primary_geometry_probe.is_some() || state.primary_geometry_probe_executing{
            return None;
        }
        let result=operation();
        drop(state);
        Some(result)
    }

    /// One coherent snapshot, without four lock acquisitions or a
    /// check-then-check window across independent worker states.
    pub(crate) fn independent_admission_idle(&self) -> bool {
        let state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        WorkerShared::independent_lane_blocker(&state, false).is_none()
    }

    pub(crate) fn hol_bypass_lane_available(&self, allow_sidecar: bool) -> bool {
        self.shared.independent_lane_available(allow_sidecar, true)
    }

    pub(crate) fn optional_dispatch_budget_ns(&self, class: KmsServiceClass, generation: u64) -> u64 {
        self.shared.metrics.timing.optional_dispatch_budget_ns(class, generation)
    }

    /// Read-only pressure authority for both wake planning and admission.
    pub(crate) fn queue_pressure_active(&self, generation: u64) -> bool {
        self.shared.metrics.timing.optional_congested_at(generation, monotonic_now_ns())
    }

    pub(crate) fn queue_pressure_phase(&self, generation: u64) -> u8 {
        self.shared.metrics.timing.queue_pressure_phase(generation, monotonic_now_ns())
    }

    pub(crate) fn optional_overlay_admission_uncongested(&self, generation: u64, now: u64) -> bool {
        let blocked = self.shared.metrics.timing.optional_overlay_blocked_at(generation, now);
        if blocked {
            self.shared.metrics.deadline_congestion_blocks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        !blocked
    }

    pub(crate) fn record_queue_pressure_limited_cycle(&self) {
        self.shared.metrics.queue_pressure_limited_cycles.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn optional_admission_uncongested(&self, generation: u64, now: u64) -> bool {
        let congested = self.shared.metrics.timing.optional_congested_at(generation, now);
        if congested {
            self.shared.metrics.deadline_congestion_blocks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        !congested
    }

    pub(crate) fn record_deadline_opportunity_repair(&self) {
        self.shared.metrics.deadline_opportunity_repairs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn optional_fixed_admission_fits(&self,
        target: oblivion_one::native::presentation_deadline::PresentationTarget,
        window: crate::native_output::presentation::kms_timing::KmsSubmitWindow,
        class: KmsServiceClass, generation: u64, now_ns: u64,
    ) -> bool {
        let allowed = if class == KmsServiceClass::OverlayDelta {
            self.optional_overlay_admission_uncongested(generation, now_ns)
        } else { self.optional_admission_uncongested(generation, now_ns) };
        if !allowed { return false; }
        let budget = self.optional_dispatch_budget_ns(class, generation);
        let fits = super::dependency::fixed_admission_fits(target, window, now_ns, budget);
        if !fits {
            self.shared.metrics.deadline_preflight_blocks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        fits
    }

    pub(crate) fn record_fence_speculation_block(&self) {
        self.shared.metrics.fence_speculation_blocks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn hol_release_guard_ns(&self) -> u64 {
        self.shared.metrics.timing.hol_release_guard_ns()
    }

    pub(crate) fn record_hol_fairness_block(&self) {
        self.shared.metrics.hol_fairness_blocks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_hol_ready_admission(&self, cursor: bool, fence_pending: bool) {
        if fence_pending {
            self.shared.metrics.hol_pending_fence_admissions.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let counter = if cursor { &self.shared.metrics.hol_ready_cursor_admissions }
            else { &self.shared.metrics.hol_ready_overlay_admissions };
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Opportunistic feedback carried by existing worker result delivery.
    /// The common empty case takes no lock; no new eventfd wake is emitted.
    pub(crate) fn take_overlay_rejection_hints(&self) -> smallvec::SmallVec<[crate::native_output::scanout::OverlayRejectionHint; 8]> {
        if !self.shared.overlay_hint_pending.swap(false, std::sync::atomic::Ordering::AcqRel) {
            return Default::default();
        }
        std::mem::take(&mut *self.shared.overlay_hints.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub(crate) fn instance_identity(&self) -> (u32, u64, u64) {
        let identity = self.shared.instance;
        (identity.process_id, identity.born_ns, identity.serial)
    }

    pub(crate) fn metrics_snapshot(&self) -> WorkerMetricsSnapshot {
        self.shared.metrics.snapshot()
    }

    pub(crate) fn dispatch_budget_ns(&self, class: KmsServiceClass, generation: u64) -> u64 {
        self.shared
            .metrics
            .timing
            .service_dispatch_budget_ns(class, generation)
            .max(super::timing::DISPATCH_GUARD_NS)
    }

    pub(crate) fn record_submit_ack_delay(&self, delay_ns: u64) {
        self.shared.metrics.timing.record_submit_ack_delay(delay_ns);
    }

    pub(crate) fn record_cursor_sidecar_promoted(&self) {
        self.shared
            .metrics
            .cursor_sidecars_promoted
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_result_mismatch(&self) {
        self.shared
            .metrics
            .result_mismatches
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_main_thread_stall(&self) {
        self.shared
            .metrics
            .main_thread_stalls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_driver_timeout_suspicion(&self) {
        self.shared
            .metrics
            .driver_timeout_suspicions
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_scheduler_queued_cancellation(&self) {
        self.shared
            .metrics
            .scheduler_queued_cancellations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_scheduler_cancel_mismatch(&self) {
        self.shared
            .metrics
            .scheduler_cancel_mismatches
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_cursor_worker_epoch_mismatch(&self) {
        self.shared
            .metrics
            .cursor_worker_epoch_mismatches
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_cursor_worker_submit_confirmed(&self) {
        self.shared
            .metrics
            .cursor_worker_submits_confirmed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_cursor_worker_queued(&self) {
        self.shared
            .metrics
            .cursor_worker_jobs_queued
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_cursor_worker_rejection_retryable(&self) {
        self.shared
            .metrics
            .cursor_worker_rejections_retryable
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_cursor_worker_rejection_fallback(&self) {
        self.shared
            .metrics
            .cursor_worker_rejections_fallback
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_cursor_worker_arbitration_consumed(&self) {
        self.shared
            .metrics
            .cursor_worker_arbitration_consumed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_worker_pacing_submit_confirmed(&self) {
        self.shared
            .metrics
            .worker_pacing_submits_confirmed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_worker_pacing_pre_submit_rejection(&self) {
        self.shared
            .metrics
            .worker_pacing_pre_submit_rejections
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_shutdown_queued_job_settled(&self) {
        self.shared
            .metrics
            .shutdown_queued_jobs_settled
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_unnotified_fatal_health_check(&self) {
        self.shared
            .metrics
            .unnotified_fatal_health_checks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn record_runtime_queue_state(&self, queue_depth: usize, kernel_inflight: bool) {
        let depth = u64::try_from(queue_depth).unwrap_or(u64::MAX);
        self.shared
            .metrics
            .runtime_queue_depth
            .store(depth, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .metrics
            .runtime_queue_depth_max
            .fetch_max(depth, std::sync::atomic::Ordering::Relaxed);
        self.shared.metrics.runtime_kernel_inflight.store(
            u64::from(kernel_inflight),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    pub(crate) fn request_quiesce(&self) {
        self.shared.request_quiesce();
    }

    pub(crate) fn begin_shutdown_quiesce(
        &self,
    ) -> Result<KmsWorkerShutdownSnapshot, KmsWorkerAdmissionError> {
        self.shared.begin_shutdown_quiesce()
    }

    pub(crate) fn force_shutdown_abandon(
        &self,
    ) -> Result<KmsWorkerForcedShutdown, KmsWorkerAdmissionError> {
        self.shared.force_shutdown_abandon()
    }

    /// A coherent transport observation. Not an admission permit.
    pub(crate) fn activity_snapshot(&self) -> (usize, bool, bool) {
        let state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        (state.queued_count(), state.executing || state.inflight.is_some(), state.inflight.is_some())
    }

    pub(crate) fn transport_idle(&self) -> bool {
        let (queued, active, _) = self.activity_snapshot();
        queued == 0 && !active
    }

    /// The cursor can promote an already pending independent sidecar, so
    /// unlike independent_admission_idle this must not require it absent.
    pub(crate) fn cursor_admission_idle(&self) -> bool {
        let state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        matches!(state.lifecycle, KmsWorkerLifecycle::Running)
            && state.queued.is_none() && state.reserved_count() == 0
            && !state.executing && state.inflight.is_none()
    }

    pub(crate) fn queue_depth(&self) -> usize {
        let state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.queued_count()
    }

    pub(crate) fn inflight(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .inflight
            .is_some()
    }

    #[cfg(test)]
    pub(crate) fn established_base_for_test(&self) -> Option<EstablishedKmsBase> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .established_base
    }

    pub(crate) fn submission_active(&self) -> bool {
        let state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.executing || state.inflight.is_some()
    }

    pub(crate) fn join(&self) -> Result<(), KmsCommitWorkerStartError> {
        let join = self
            .join
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(join) = join {
            let started = Instant::now();
            join.join().map_err(|_| KmsCommitWorkerStartError::Thread)?;
            self.shared.metrics.join_ns_total.fetch_add(
                u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
struct ExecutingDirectCandidateGuard {
    shared: Arc<WorkerShared>,
    candidate: Option<DirectScanoutCandidateKey>,
    transferred: bool,
}

impl ExecutingDirectCandidateGuard {
    fn from_dequeued(
        shared: &Arc<WorkerShared>,
        candidate: Option<DirectScanoutCandidateKey>,
    ) -> Self {
        Self {
            shared: Arc::clone(shared),
            candidate,
            transferred: false,
        }
    }

    fn transfer_to_inflight(&mut self, job: &KmsCommitJob, updates: &[AtomicOverlayUpdate], submit_returned_at_ns: u64, modern_color:bool) {
        #[cfg(test)]
        if let Some(pause) = self.shared.take_post_submit_pause_for_test() {
            pause.pause();
        }

        let bundle = job.identity();
        let presentation = (job.presentation_mode(), job.content_type());
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending_overlays = if state.property_deltas_enabled {
            let previous = if state.confirmed_presentation.is_some_and(|proof| proof.exact_overlay_domain(job)) {
                state.confirmed_overlays.clone()
            } else {
                Default::default()
            };
            super::queue::next_overlay_assignments(previous, updates)
        } else {
            Default::default()
        };
        state.pending_detaches = if state.property_deltas_enabled && !modern_color
            && job.owners.color().is_none() && !state.color.owns_color()
            && !job.presentation_mode().is_async()
        {
            let previous = if state.confirmed_presentation.is_some_and(|proof| proof.exact_overlay_domain(job)) {
                std::mem::take(&mut state.confirmed_detaches)
            } else {
                Default::default()
            };
            super::queue::next_confirmed_detaches(previous, updates)
        } else {
            Default::default()
        };
        // The exact submitted cursor state becomes evidence only at ACK.
        // A qualified combined late-motion commit may also establish it;
        // unrelated primary/overlay/color writes still break the chain.
        state.pending_cursor = if state.property_deltas_enabled && !modern_color
            && !state.color.owns_color() && job.owners.color().is_none()
            && (matches!(job.primary, KmsPrimaryUpdate::Unchanged)
                || (job.owners.late_motion().is_some()
                    && matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. })
                    && job.primary_geometry.is_none()))
            && updates.is_empty() && !job.presentation_mode().is_async()
        {
            match job.cursor {
                KmsCursorUpdate::Set(cursor) if cursor.visible => Some(cursor),
                _ => None,
            }
        } else { None };
        if let Some(program) = job.owners.color() {
            state.color.submit(bundle, program.clone());
        } else if modern_color {
            if matches!(job.primary, KmsPrimaryUpdate::Framebuffer { .. }) {
                state.color.submit_identity(bundle);
            }
            // Independent cursor ACK does not replace the primary program.
        } else if state.color.owns_color() {
            state.color.invalidate();
        }
        state.inflight = Some(WorkerInFlight {
            primary_geometry: job.primary_geometry,
            bundle,
            presentation_properties: (state.property_deltas_enabled && !state.color.owns_color()).then_some(presentation),
            token: job.token,
            transaction_id: job.transaction_id,
            output_generation: job.output_epoch.get(),
            kind: job.kind,
            direct_content_key: self.candidate,
            submit_returned_at_ns,
            pacing_ticket: job.pacing_ticket,
        });
        state.established_base = Some(EstablishedKmsBase::Pending(bundle));
        state.executing = false;
        state.executing_direct_content_key = None;
        state.executing_primary_transaction_id = None;
        state.executing_bundle_identity = None;
        state.executing_primary = None;
        state.phase = KmsWorkerPhase::KernelInFlight;
        self.transferred = true;
    }
}

impl Drop for ExecutingDirectCandidateGuard {
    fn drop(&mut self) {
        // Successful transfer already cleared the executing state while
        // publishing the in-flight identity under the same mutex.
        if self.transferred {
            return;
        }
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.executing = false;
        state.executing_primary_transaction_id = None;
        state.executing_bundle_identity = None;
        state.executing_primary = None;
        if state.inflight.is_none() {
            state.phase = KmsWorkerPhase::Idle;
        }
        if state.executing_direct_content_key == self.candidate {
            state.executing_direct_content_key = None;
        }
    }
}

#[derive(Debug)]
pub(crate) struct AtomicKmsWorkerExecutor {
    pub(super) submitter: AtomicCommitSubmitter,
    pub(super) cursor_deltas_rejected: std::sync::atomic::AtomicBool,
    pub(super) property_deltas: bool,
}

#[path = "presentation_executor.rs"]
mod presentation_executor;
#[path = "modern_color_executor.rs"]
mod modern_color_executor;

impl Drop for KmsCommitWorkerHandle {
    fn drop(&mut self) {
        self.request_quiesce();
        let _ = self.join();
    }
}

fn set_worker_phase_locked(state: &mut super::queue::WorkerState, phase: KmsWorkerPhase) {
    state.phase = phase;
    if let Some(primary) = state.executing_primary.as_mut() {
        match phase {
            KmsWorkerPhase::DequeuedWaitingPredecessor => {
                primary.phase = AttachablePrimaryPhase::DequeuedWaitingPredecessor;
            }
            KmsWorkerPhase::CollectingSidecar => {
                primary.phase = AttachablePrimaryPhase::CollectingSidecar;
            }
            KmsWorkerPhase::FrozenForValidation
            | KmsWorkerPhase::TestOnly
            | KmsWorkerPhase::SubmitIoctl
            | KmsWorkerPhase::KernelInFlight
            | KmsWorkerPhase::Idle => state.executing_primary = None,
        }
    }
}

/// Retain a reversible candidate for optional independent cursor work.
/// The original cursor pin and bundle stay alive until validation resolves.
/// Do not replace a separately owned original cursor transaction.
struct IndependentFusionFallback {
    sidecar: CursorSidecar,
    original_owner: Option<KmsCursorOwner>,
    original_cursor: KmsCursorUpdate,
    original_pin: Option<crate::native_output::output::CursorFramebufferPin>,
    original_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    original_test_policy: super::KmsCommitTestPolicy,
}

impl IndependentFusionFallback {
    fn reversible(job: &KmsCommitJob, sidecar: &CursorSidecar) -> bool {
        matches!(sidecar.coupling, super::CursorSidecarCoupling::Independent)
            && job.owners.cursor().is_none_or(|owner| owner.sidecar_id.is_none()
                && job.owners.primary_transaction_id() == Some(owner.transaction.id()))
            && matches!(job.primary_cursor_presentation, super::KmsPrimaryCursorPresentation::Preserve)
    }

    fn capture(job: &mut KmsCommitJob, sidecar: &CursorSidecar) -> Option<Self> {
        (Self::reversible(job, sidecar)
            && (job.test_policy.primary == KmsTestOnlyPolicy::Required
                || sidecar.test_policy == KmsTestOnlyPolicy::Required
                || job.overlay.requires_combined_test()))
        .then(|| Self {
            sidecar: sidecar.clone(),
            original_owner: job.owners.swap_cursor_owner(None),
            original_cursor: std::mem::replace(&mut job.cursor, KmsCursorUpdate::Unchanged),
            original_pin: job.cursor_pin.take(),
            original_delivery: job.cursor_delivery,
            original_test_policy: job.test_policy,
        })
    }

    fn restore(self, job: &mut KmsCommitJob) -> CursorSidecar {
        job.cursor = self.original_cursor;
        job.cursor_pin = self.original_pin;
        job.cursor_delivery = self.original_delivery;
        job.owners.swap_cursor_owner(self.original_owner);
        job.test_policy = self.original_test_policy;
        // The fused TEST_ONLY failed, so qualify the original primary again
        // before a real ioctl; never use the old skip proof for this retry.
        job.test_policy.primary = KmsTestOnlyPolicy::Required;
        self.sidecar
    }
}

fn collect_cursor_sidecar_before_freeze(
    shared: &Arc<WorkerShared>,
    job: &mut KmsCommitJob,
    fusion_backoff: &mut super::dependency::FusionBackoff,
) -> (bool, Option<CursorSidecar>, Option<IndependentFusionFallback>) {
    #[cfg(test)]
    if let Some(pause) = shared.take_collecting_pause_for_test() {
        {
            let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            set_worker_phase_locked(&mut state, KmsWorkerPhase::CollectingSidecar);
        }
        pause.pause();
    }

    // The immutable plane footprint need not be translated under the
    // admission mutex. Only the mailbox claim and ownership change do.
    let dependencies = super::dependency::CommitDependencies::from_job(job);
    // Read history only for an exact fixed target where speculative cost
    // can actually change the decision. Do not hold the admission mutex.
    let fixed_window = job.fixed_target().filter(|target| !target.estimated && target.is_binding())
        .and_then(|_| job.fixed_submit_window());
    let test_budget = fixed_window.map(|_| shared.metrics.timing.speculative_test_budget_ns()).unwrap_or(0);
    let (running, returned_sidecar, fallback) = {
        let mut state = shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !matches!(state.lifecycle, KmsWorkerLifecycle::Running) {
            return (false, None, None);
        }
        set_worker_phase_locked(&mut state, KmsWorkerPhase::CollectingSidecar);
        let primary_id = job.owners.primary_transaction_id();
        let overlay_carrier = state.overlay_cursor_fusion_enabled
            && WorkerShared::overlay_cursor_carrier_for_job(job).is_some();
        let eligible_job = (matches!(job.primary, KmsPrimaryUpdate::Framebuffer { .. })
            && !job.presentation_mode().is_async()
            && (primary_id.is_some() || matches!(job.cursor, KmsCursorUpdate::Unchanged)))
            || overlay_carrier;
        let claimed =
            match (eligible_job, job.reservation) {
                (true, FramePresentationReservation::Fixed(target)) => state
                    .cursor_sidecar
                    .claim_for(job.output_id, job.output_epoch.get(), job.crtc_id, target, primary_id),
                (
                    true,
                    FramePresentationReservation::Variable(_)
                    | FramePresentationReservation::DeferredO1(_)
                    | FramePresentationReservation::DeferredVrr(_),
                )
                | (false, _) => None,
            };
        let (claimed, rejected) = match claimed {
            Some(sidecar) => match sidecar.plan_fusion(job, dependencies.as_ref()) {
                Ok(_) => {
                    use super::dependency::{FusionCandidate, select_fusion_candidate};
                    use super::cursor_sidecar::CursorFusionBlocker;
                    let requires_test = job.test_policy.primary == KmsTestOnlyPolicy::Required
                        || sidecar.test_policy == KmsTestOnlyPolicy::Required
                        || job.overlay.requires_combined_test();
                    let original_requires_test = job.test_policy.effective() == KmsTestOnlyPolicy::Required
                        || job.overlay.requires_combined_test();
                    let optional = matches!(sidecar.coupling, super::CursorSidecarCoupling::Independent);
                    let candidate = if optional {
                        select_fusion_candidate(
                            monotonic_now_ns(),
                            fixed_window.map(|window| window.commit_complete_deadline_ns()),
                            fixed_window.map(|window| window.dispatch_budget_ns()).unwrap_or(0),
                            test_budget, requires_test, original_requires_test,
                            IndependentFusionFallback::reversible(job, &sidecar),
                        )
                    } else { FusionCandidate::Qualified };
                    let blocker = if candidate == FusionCandidate::PreservePrimary {
                        Some(CursorFusionBlocker::DeadlineBudget)
                    } else if optional && requires_test && fusion_backoff.blocked(
                        super::dependency::FusionScope::for_job(job), monotonic_now_ns(),
                    ) {
                        Some(CursorFusionBlocker::DriverCooldown)
                    } else { None };
                    if let Some(blocker) = blocker {
                        shared.metrics.cursor_fusion_blockers[blocker as usize]
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        (None, Some(sidecar))
                    } else {
                        (Some(sidecar), None)
                    }
                }
                Err(blocker) => {
                    shared.metrics.cursor_fusion_blockers[blocker as usize]
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    (None, Some(sidecar))
                }
            },
            None => (None, None),
        };
        let returned = if claimed.is_none() {
            rejected.or_else(|| {
                primary_id
                    .and_then(|primary_id| state.cursor_sidecar.take_must_bundle_with(primary_id))
            })
        } else {
            None
        };
        let fallback = claimed.as_ref().and_then(|sidecar| IndependentFusionFallback::capture(job, sidecar));
        if let Some(sidecar) = claimed {
            shared
                .metrics
                .cursor_sidecars_claimed
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            attach_sidecar(job, sidecar);
            let identity = job.identity();
            state.executing_bundle_identity = Some(identity);
            if let Some(primary) = state.executing_primary.as_mut() {
                primary.bundle_identity = identity;
            }
        }
        state.phase = KmsWorkerPhase::FrozenForValidation;
        state.executing_primary = None;
        state.executing_overlay = None;
        (true, returned, fallback)
    };
    #[cfg(test)]
    if running && let Some(pause) = shared.take_frozen_pause_for_test() {
        pause.pause();
    }
    (running, returned_sidecar, fallback)
}

fn attach_sidecar(job: &mut KmsCommitJob, sidecar: CursorSidecar) {
    let sidecar_id = sidecar.id;
    let sidecar_transaction_id = sidecar.transaction.id();
    let sidecar_revision = sidecar.revision;
    let sidecar_delivery = sidecar.cursor_delivery;
    let sidecar_trace_reveal = sidecar.trace_reveal;
    let sidecar_assignment = sidecar.assignment.clone();
    job.cursor = match &sidecar.assignment {
        crate::native_output::CursorPlaneAssignment::Atomic {
            state: Some(state), ..
        } => KmsCursorUpdate::Set(state.clone()),
        crate::native_output::CursorPlaneAssignment::Atomic { state: None, .. }
        | crate::native_output::CursorPlaneAssignment::Disabled => KmsCursorUpdate::Disable,
        crate::native_output::CursorPlaneAssignment::Unchanged => KmsCursorUpdate::Unchanged,
    };
    job.cursor_delivery = sidecar.cursor_delivery;
    job.cursor_pin = sidecar.lease;
    job.owners.replace_cursor(KmsCursorOwner {
        transaction: sidecar.transaction,
        sidecar_id: Some(sidecar.id),
        revision: sidecar.revision,
        capability_key: sidecar.capability_key,
        trace_reveal: sidecar_trace_reveal,
    });
    job.test_policy.cursor = sidecar.test_policy;
    crate::pointer_debug::cursor_presentation_log_lazy(|| {
        format!(
            "event=cursor_sidecar_selected sidecar_id={} sidecar_transaction_id={} sidecar_revision={:?} sidecar_delivery={:?} sidecar_assignment={:?} selected_transaction_id={} selected_token={} selected_cursor={:?}",
            sidecar_id.get(),
            sidecar_transaction_id.get(),
            sidecar_revision,
            sidecar_delivery,
            sidecar_assignment,
            job.transaction_id.get(),
            job.token.get(),
            job.cursor
        )
    });
}

fn publish_terminal_sidecar_return(
    shared: &Arc<WorkerShared>,
    primary_transaction_id: Option<OutputTransactionId>,
    reason: CursorSidecarReturnReason,
) -> bool {
    let Some(primary_transaction_id) = primary_transaction_id else {
        return true;
    };
    let sidecar = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .cursor_sidecar
        .take_must_bundle_with(primary_transaction_id);
    sidecar.is_none_or(|sidecar| {
        publish_event(
            shared,
            KmsWorkerEvent::CursorSidecarReturned { sidecar, reason },
        )
    })
}

fn record_cursor_motion_freshness(shared: &WorkerShared,
    freshness: Option<super::cursor_motion::MotionFreshness>) {
    use super::cursor_motion::MotionFreshness;
    use std::sync::atomic::Ordering;
    let Some(freshness) = freshness else { return; };
    let counter = match freshness {
        MotionFreshness::Exact => &shared.metrics.cursor_motion_samples_exact,
        MotionFreshness::NewerPosition => &shared.metrics.cursor_motion_samples_newer,
        MotionFreshness::Incompatible => &shared.metrics.cursor_motion_samples_incompatible,
        MotionFreshness::Unknown => &shared.metrics.cursor_motion_samples_unknown,
    };
    counter.fetch_add(1, Ordering::Relaxed);
}

fn run_worker(shared: Arc<WorkerShared>, executor: Arc<dyn KmsCommitExecutor>) {
    let modern_color=executor.modern_color_contract();
    let mut dispatch_models = KmsDispatchModels::default();
    let mut queue_pressure = super::timing::QueuePressure::default();
    let mut overlay_rejections = super::test_cache::OverlayRejectionCache::default();
    let mut overlay_test_cache = super::test_cache::OptionalOverlayTestCache::default();
    let mut fusion_backoff = super::dependency::FusionBackoff::default();
    let overlay_test_cache_enabled = std::env::var_os("TYPHON_KMS_OVERLAY_TEST_CACHE")
        .is_none_or(|value| value == "1");
    // Default on; retain exact semantic and driver qualification gates.
    let late_motion_enabled = !modern_color && std::env::var_os("TYPHON_KMS_CURSOR_LATE_MOTION").is_none_or(|v| v == "1");
    let early_motion_enabled = late_motion_enabled
        && std::env::var_os("TYPHON_KMS_CURSOR_EARLY_MOTION").is_none_or(|v| v == "1");
    // Experimental: refresh the optional combined-latch safety window,
    // never the primary's advisory target. Separate from independent bypass.
    let mut late_motion_driver_rejected = false;
    let mut combined_motion_driver_rejected = false;
    let rt_worker = scheduling_qos::current_kms_rt_worker();
    'jobs: loop {
        let Some(work) = take_next_work(&shared) else {
            return;
        };
        let ExecutingKmsJob {
            mut job,
            direct_candidate,
            dequeued_at,
        } = match work {
            WorkerWork::Job(job) => job,
            WorkerWork::PrimaryGeometryProbe(probe) => {
                overlay_test_cache.clear();
                overlay_rejections.clear();
                fusion_backoff.clear();
                let _fair = scheduling_qos::inhibit_kms_diagnostic_rt(rt_worker);
                run_primary_geometry_probe(&shared, &executor, probe);
                continue;
            }
        };
        scheduling_qos::prepare_kms_commit_rt(rt_worker);
        let service_class = KmsServiceClass::from_kind(job.kind);
        dispatch_models.bind_presentation_domain(
            service_class, job.output_id, job.output_epoch.get(), job.crtc_id,
            job.fixed_submit_window().and_then(|window| window.mode_key()),
            job.presentation_mode(),
        );
        if service_class == KmsServiceClass::CursorPlaneDelta {
            if let FramePresentationReservation::Fixed(target) = job.reservation {
                dispatch_models
                    .model_mut(service_class)
                    .set_cursor_recovery_window(
                        target.refresh_interval.as_nanos().min(u128::from(u64::MAX)) as u64,
                    );
            }
        }
        #[cfg(test)]
        if let Some(pause) = shared.take_dequeue_pause_for_test() {
            pause.pause();
        }
        let mut executing = ExecutingDirectCandidateGuard::from_dequeued(&shared, direct_candidate);
        let now_ns = monotonic_now_ns();
        dispatch_models
            .model_mut(service_class)
            .age_tail_guard(now_ns);
        // The submit window's wake stays the reference for dispatch-tail
        // fairness; the worker itself may wake earlier (see held_wake_at).
        let planned_worker_wake_at = job.presentation_timing.worker_wake_at_ns();
        let normal_wake = held_wake_at(
            &job,
            service_class,
            dispatch_models.model(service_class),
        );
        let worker_wake_at = fence_adjusted_held_wake(&job, service_class, held_commit_policy(), normal_wake);
        if worker_wake_at < normal_wake {
            shared.metrics.fence_prediction_early_handoffs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let wait_armed = match job.presentation_timing {
            KmsPresentationTiming::Fixed(_) => job
                .reason()
                .is_some_and(|reason| worker_wait_is_armed(reason, worker_wake_at, now_ns)),
            KmsPresentationTiming::Variable { .. } => {
                !job.presentation_timing.is_eligible_at(now_ns)
            }
        };
        let actual_worker_wait_returned_at = if wait_armed {
            let Some(returned_at) = wait_for_job_wake(&shared, &job, service_class, worker_wake_at) else {
                drop(executing);
                quiesce_with_jobs(&shared, vec![job]);
                return;
            };
            returned_at
        } else {
            now_ns
        };
        if wait_armed && actual_worker_wait_returned_at > worker_wake_at {
            shared
                .metrics
                .late_wakeups
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let pre_submit_started_at = actual_worker_wait_returned_at;
        if modern_color { job.test_policy.primary=KmsTestOnlyPolicy::Required; }
        let (running, returned_sidecar, mut fusion_fallback) =
            collect_cursor_sidecar_before_freeze(&shared, &mut job, &mut fusion_backoff);
        if let Some(sidecar) = returned_sidecar
            && !publish_event(
                &shared,
                KmsWorkerEvent::CursorSidecarReturned {
                    sidecar,
                    reason: CursorSidecarReturnReason::RequiredPrimaryPassedFreeze,
                },
            )
        {
            drop(executing);
            quiesce_with_jobs(&shared, vec![job]);
            return;
        }
        if !running {
            drop(executing);
            quiesce_with_jobs(&shared, vec![job]);
            return;
        }

        let mut retries = 0u8;
        // Freeze the actual bundle once. Negative evidence only suppresses
        // the exact optional configuration; it never qualifies a replacement.
        let mut prepared_overlays = job.overlay.kms_updates();
        let positive_test_candidate = !modern_color && overlay_test_cache_enabled && job.test_policy.effective() == KmsTestOnlyPolicy::Skip;
        let negative_test_candidate = !modern_color && job.primary_coverage.is_complete()
            && matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. });
        let (mut rejection_key, mut overlay_test_key) = if job.overlay.requires_combined_test()
            && (positive_test_candidate || negative_test_candidate) {
            let state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            let color = executor.overlay_test_color_revision();
            let rejection = if negative_test_candidate {
                prepared_overlays.as_ref().ok().and_then(|updates|
                    super::test_cache::OverlayRejectionKey::for_job(&job, &state, updates, color))
            } else { None };
            let positive = if positive_test_candidate {
                prepared_overlays.as_ref().ok().and_then(|updates|
                    super::test_cache::OptionalOverlayTestKey::for_job(&job, &state, updates, color))
            } else { None };
            (rejection, positive)
        } else { (None, None) };
        if rejection_key.as_ref().is_some_and(|key| overlay_rejections.lookup(key, monotonic_now_ns()))
            && job.overlay.discard_batch_attachments()
        {
            shared.metrics.overlay_rejection_cache_hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            job.test_policy.primary = KmsTestOnlyPolicy::Required;
            prepared_overlays = job.overlay.kms_updates();
            rejection_key = None;
            overlay_test_key = None;
        }
        let mut subset_retry_used = false;
        let cached_overlay_test = if let Some(key) = &overlay_test_key {
            overlay_test_cache.lookup(key)
        } else {
            overlay_test_cache.clear();
            false
        };
        // Per-plane probe success is not proof of a multi-plane configuration.
        // Qualify the full immutable batch with the actual primary and cursor.
        if job.overlay.requires_combined_test() {
            job.test_policy.primary = KmsTestOnlyPolicy::Required;
        }
        while !cached_overlay_test && matches!(job.test_policy.effective(), KmsTestOnlyPolicy::Required) {
            let test = {
                let _fair = scheduling_qos::inhibit_kms_diagnostic_rt(rt_worker);
                let _submit_gate = shared
                    .submit_gate
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut state = shared
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !matches!(state.lifecycle, KmsWorkerLifecycle::Running) {
                    None
                } else {
                    set_worker_phase_locked(&mut state, KmsWorkerPhase::TestOnly);
                    drop(state);
                    let test_started_ns = monotonic_now_ns();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let updates = prepared_overlays.as_ref().map_err(|error|
                            KmsWorkerSubmitFailure { error: error.clone() })?;
                        executor.test_with_prepared_overlays(&job, updates)
                    }));
                    let test_duration_ns = monotonic_now_ns().saturating_sub(test_started_ns);
                    Some((result, test_duration_ns))
                }
            };
            let Some(test) = test else {
                quiesce_with_jobs(&shared, vec![job]);
                return;
            };
            let (test_result, test_duration_ns) = test;
            shared.metrics.timing.record_test_only(test_duration_ns);
            match (test_result, test_duration_ns) {
                (Ok(Ok(())), duration_ns) => {
                    job.test_only_duration_ns = Some(job.test_only_duration_ns.unwrap_or(0).saturating_add(duration_ns));
                    break;
                }
                (Ok(Err(failure)), duration_ns) => {
                    overlay_test_key = None;
                    overlay_test_cache.clear();
                    if let Some(key) = rejection_key.take()
                        && failure.error.kind == AtomicKmsErrorKind::TestOnlyRejected
                        && failure.error.raw_os_error() == Some(libc::EINVAL)
                        && key.context_matches(executor.overlay_test_color_revision())
                    {
                        if let Some(hint) = key.isolated_rejection_hint() {
                            let mut hints = shared.overlay_hints.lock().unwrap_or_else(|p| p.into_inner());
                            if hints.len() == 8 { hints.remove(0); }
                            hints.push(hint);
                            shared.overlay_hint_pending.store(true, std::sync::atomic::Ordering::Release);
                        }
                        overlay_rejections.record(key, monotonic_now_ns());
                        shared.metrics.overlay_rejection_cache_records.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    if failure.error.kind == AtomicKmsErrorKind::TestOnlyRejected
                        && let Some(fallback) = fusion_fallback.take()
                    {
                        let fused_identity = job.identity();
                        let interval = job.fixed_target().map_or(0, |target|
                            target.refresh_interval.as_nanos().min(u128::from(u64::MAX)) as u64);
                        // A failed combined test is not proof that the cursor
                        // caused failure. Throttle only optional speculation.
                        fusion_backoff.reject(super::dependency::FusionScope::for_job(&job),
                            monotonic_now_ns(), interval);
                        shared.metrics.cursor_fusion_test_fallbacks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let sidecar = fallback.restore(&mut job);
                        job.test_only_duration_ns = Some(job.test_only_duration_ns.unwrap_or(0).saturating_add(duration_ns));
                        {
                            let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                            state.executing_bundle_identity = Some(job.identity());
                        }
                        if !publish_event(&shared, KmsWorkerEvent::CursorSidecarReturned {
                            sidecar,
                            reason: CursorSidecarReturnReason::RequiredPrimaryPassedFreeze,
                        }) {
                            retain_fatal_job(&shared, job, false);
                            return;
                        }
                        invalidate_queued_dependents(
                            &shared,
                            fused_identity,
                            ValidationBaseInvalidationReason::BundleMismatch,
                        );
                        continue;
                    }
                    if failure.error.kind == AtomicKmsErrorKind::TestOnlyRejected
                        && job.primary_coverage.is_complete()
                        && matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. })
                        && job.fixed_target().is_some_and(|target| target.is_binding())
                        && job.fixed_submit_window().is_some_and(|window| {
                            let model = dispatch_models.model(service_class);
                            model.has_warm_dispatch_history()
                                && overlay_subset_retry_fits(
                                    monotonic_now_ns(),
                                    window.commit_complete_deadline_ns(),
                                    duration_ns,
                                    model.dispatch_budget_ns(),
                                )
                        })
                        && !subset_retry_used
                        && job.owners.color().is_none()
                        && job.overlay.reduce_optional_batch()
                    {
                        subset_retry_used = true;
                        shared.metrics.overlay_subset_retries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        prepared_overlays = job.overlay.kms_updates();
                        job.test_only_duration_ns = Some(job.test_only_duration_ns.unwrap_or(0).saturating_add(duration_ns));
                        continue;
                    }
                    if failure.error.kind == AtomicKmsErrorKind::TestOnlyRejected
                        && job.primary_coverage.is_complete()
                        && matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. })
                        && job.owners.color().is_none()
                        && job.overlay.discard_batch_attachments()
                    {
                        shared.metrics.overlay_full_fallbacks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        job.test_only_duration_ns = Some(job.test_only_duration_ns.unwrap_or(0).saturating_add(duration_ns));
                        // Retest primary + detaches, keeping existing visible
                        // leases alive until the successful real pageflip.
                        prepared_overlays = job.overlay.kms_updates();
                        continue;
                    }
                    job.test_only_duration_ns = Some(job.test_only_duration_ns.unwrap_or(0).saturating_add(duration_ns));
                    shared
                        .metrics
                        .jobs_rejected
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if !publish_terminal_sidecar_return(
                        &shared,
                        job.owners.primary_transaction_id(),
                        CursorSidecarReturnReason::RequiredPrimaryTerminal,
                    ) {
                        return;
                    }
                    invalidate_queued_dependents(
                        &shared,
                        job.identity(),
                        ValidationBaseInvalidationReason::PredecessorTerminal,
                    );
                    if !publish_event(
                        &shared,
                        KmsWorkerEvent::TestRejected {
                            job,
                            error: failure.error,
                        },
                    ) {
                        return;
                    }
                    continue 'jobs;
                }
                (Err(_), duration_ns) => {
                    job.test_only_duration_ns = Some(duration_ns);
                    retain_fatal_job(&shared, job, false);
                    mark_fatal(&shared, KmsWorkerFatalReason::Panic, false);
                    return;
                }
            }
        }
        // Release the extra sidecar reference before the real ioctl.
        drop(fusion_fallback);
        if matches!(job.test_policy.effective(), KmsTestOnlyPolicy::Required) {
            scheduling_qos::prepare_kms_commit_rt(rt_worker);
        }
        let pre_submit_completed_at = monotonic_now_ns();
        // Compute once outside the submission gate. The active dispatch
        // history is already scoped to service class, output and mode.
        let combined_motion = matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. });
        let final_cursor_budget = if service_class == KmsServiceClass::CursorPlaneDelta
            || (combined_motion && job.owners.cursor().is_some()
                && job.test_policy.effective() == KmsTestOnlyPolicy::Skip) {
            job.fixed_submit_window().map(|window| dispatch_models.model(service_class)
                .remaining_ioctl_budget_ns(window.dispatch_budget_ns()))
        } else { None };
        let mut revalidate_cached_retry = false;
        loop {
            let mut speculative_rejection = None;
            let mut revalidation_failed = false;
            let submission = {
                let _submit_gate = shared
                    .submit_gate
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut state = shared
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !matches!(state.lifecycle, KmsWorkerLifecycle::Running) {
                    None
                } else {
                    set_worker_phase_locked(&mut state, KmsWorkerPhase::SubmitIoctl);
                    let deltas_enabled = !modern_color && state.property_deltas_enabled && !state.color.owns_color() && job.owners.color().is_none();
                    let cached_confirmation_valid = cached_overlay_test
                        && overlay_test_key.as_ref().is_some_and(|key| key.confirmation_still_matches(&state, executor.overlay_test_color_revision()));
                    let confirmed = if deltas_enabled {
                        state
                            .confirmed_presentation
                            .and_then(|proof| proof.for_job(&job))
                    } else {
                        None
                    };
                    let confirmed_cursor = if confirmed == Some((job.presentation_mode(), job.content_type())) {
                        state.confirmed_cursor
                    } else { None };
                    let confirmed_geometry = if deltas_enabled {
                        state.confirmed_presentation.and_then(|proof| proof.geometry_for_job(&job))
                    } else { None };
                    let confirmed_overlays = if deltas_enabled
                        && !job.overlay.is_unchanged()
                        && state.confirmed_presentation.is_some_and(|proof| proof.exact_overlay_domain(&job))
                    {
                        let mut proof = state.confirmed_overlays.clone();
                        proof.extend_from_slice(&state.confirmed_detaches);
                        proof
                    } else {
                        Default::default()
                    };
                    drop(state);
                    let submit_started_at = monotonic_now_ns();
                    let overlap = job.reservation.overlap_context();
                    speculative_rejection = if job.owners.deferred_cursor()
                        && !final_cursor_budget.is_some_and(|budget|
                            super::deferred_cursor::final_cursor_latch_fits(job.presentation_timing, submit_started_at, budget))
                    { Some(ValidationBaseInvalidationReason::DeferredCursorExpired) } else { overlap.and_then(|context| {
                        if submit_started_at > context.expires_at.get() {
                            Some(ValidationBaseInvalidationReason::SpeculativeExpired)
                        } else if context.owner_generation.is_some_and(|(output,generation)| {
                            output != job.output_id.get() ||
                            shared.vrr_owner_epoch.get().is_none_or(|epoch| epoch.load(std::sync::atomic::Ordering::Acquire) != generation)
                        }) {
                            Some(ValidationBaseInvalidationReason::SpeculativeContextChanged)
                        } else { None }
                    }) };
                    if speculative_rejection.is_some() {
                        None
                    } else {
                    let mut motion_freshness = None;
                    let mut motion_decision = None;
                    let mut motion_deadline_blocked = false;
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let updates = prepared_overlays.as_ref().map_err(|error|
                            KmsWorkerSubmitFailure { error: error.clone() })?;
                        if cached_overlay_test && (!cached_confirmation_valid || revalidate_cached_retry) {
                            let _fair = scheduling_qos::inhibit_kms_diagnostic_rt(rt_worker);
                            let started = monotonic_now_ns();
                            let test = executor.test_with_prepared_overlays(&job, updates);
                            let elapsed = monotonic_now_ns().saturating_sub(started);
                            shared.metrics.timing.record_test_only(elapsed);
                            job.test_only_duration_ns = Some(job.test_only_duration_ns.unwrap_or(0).saturating_add(elapsed));
                            overlay_test_key = None;
                            overlay_test_cache.clear();
                            revalidation_failed = test.is_err();
                            test?;
                        } else if cached_overlay_test {
                            shared.metrics.overlay_test_cache_hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        // Finish policy/deadline checks before observing the
                        // mailbox. Classification and claim share one sample.
                        let motion_driver_rejected = if combined_motion {
                            combined_motion_driver_rejected
                        } else { late_motion_driver_rejected };
                        let combined_deadline = if combined_motion && final_cursor_budget.is_some() {
                            super::deferred_cursor::combined_cursor_latch_deadline(
                                job.presentation_timing, job.fixed_target(), monotonic_now_ns(),
                                late_motion_enabled && reactive_cursor_latch_enabled(),
                            )
                        } else { None };
                        // Freeze policy once; reload cannot alter an in-flight latch.
                        let combined_cursor_budget = final_cursor_budget.map(|budget| {
                            if let Some(deadline) = combined_deadline {
                                oblivion_one::hot_policy::cursor_budget(budget, || deadline.saturating_sub(monotonic_now_ns()))
                            } else { budget }
                        });
                        let allow_claim = late_motion_enabled && !motion_driver_rejected
                            && !cached_overlay_test && updates.is_empty()
                            && (!combined_motion || combined_cursor_budget.is_some_and(|budget|
                                super::deferred_cursor::combined_cursor_latch_fits(
                                    combined_deadline, monotonic_now_ns(), budget)));
                        let observed = if job.owners.cursor().is_some()
                            && matches!(&job.cursor, KmsCursorUpdate::Set(state) if state.visible)
                        { shared.cursor_motion.observe_for_latch() } else { Ok(None) };
                        let (freshness, decision) = match observed {
                            Ok(observed) => shared.cursor_motion.select_observed_motion(&job, observed, allow_claim),
                            Err(()) => (Some(super::cursor_motion::MotionFreshness::Unknown),
                                super::cursor_motion::AuthoritativeLatch::Revoked),
                        };
                        motion_freshness = freshness;
                        if allow_claim {
                            use super::cursor_motion::AuthoritativeLatch;
                            motion_decision = Some(decision);
                            let proof = match decision {
                                AuthoritativeLatch::Latched(proof) => Some(proof),
                                AuthoritativeLatch::Revoked | AuthoritativeLatch::Unqualified
                                    | AuthoritativeLatch::Incompatible => None,
                                _ if early_motion_enabled && !combined_motion && decision.allows_preview() => {
                                    // Fixed speculative motion must leave a
                                    // complete residual ioctl budget. The
                                    // normal authoritative cursor remains
                                    // best effort, even on a missed deadline.
                                    if final_cursor_budget.is_some_and(|budget|
                                        !super::deferred_cursor::final_cursor_latch_fits(
                                            job.presentation_timing, monotonic_now_ns(), budget))
                                    {
                                        motion_deadline_blocked = true;
                                        None
                                    } else {
                                        super::cursor_motion::claim_early_preview(
                                            &shared.cursor_preview_window, &shared.cursor_preview, &job)
                                    }
                                },
                                _ => None,
                            };
                            if let Some(proof) = proof {
                                job.cursor = KmsCursorUpdate::Set(proof.latest.state);
                                job.owners.apply_late_motion(proof);
                            }
                        }
                        // Optional combined motion may not spend the last
                        // service margin of the mandatory primary. Roll back
                        // the override, not the primary's frozen ownership.
                        if combined_motion && job.owners.late_motion().is_some()
                            && !combined_cursor_budget.is_some_and(|budget|
                                super::deferred_cursor::combined_cursor_latch_fits(
                                    combined_deadline, monotonic_now_ns(), budget))
                        {
                            let proof = job.owners.restore_late_motion().expect("checked late motion");
                            job.cursor = KmsCursorUpdate::Set(proof.original_state);
                            motion_deadline_blocked = true;
                        }
                        if job.owners.deferred_cursor() && (job.owners.late_motion().is_none()
                            || !final_cursor_budget.is_some_and(|budget|
                                super::deferred_cursor::final_cursor_latch_fits(
                                    job.presentation_timing, monotonic_now_ns(), budget))) {
                            // Geometry/authorization checks consumed the last
                            // of the lease. Return the original exact owner.
                            if let Some(proof) = job.owners.restore_late_motion() {
                                job.cursor = KmsCursorUpdate::Set(proof.original_state);
                                motion_deadline_blocked = true;
                            }
                            speculative_rejection = Some(ValidationBaseInvalidationReason::DeferredCursorExpired);
                            return Err(KmsWorkerSubmitFailure { error: AtomicKmsError::new(
                                AtomicKmsErrorKind::Busy, "deferred cursor authorization expired") });
                        }
                        let result = executor.submit_with_prepared_overlays(&job, updates,
                            deltas_enabled, confirmed, &confirmed_overlays, confirmed_geometry, confirmed_cursor);
                        if result.is_err() && let Some(proof) = job.owners.restore_late_motion() {
                            job.cursor = KmsCursorUpdate::Set(proof.original_state);
                            // A failed ioctl did not present the override. Fall
                            // back to the original frozen job for capability errors.
                            if result.as_ref().err().is_some_and(|failure| matches!(
                                failure.error.raw_os_error(), Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
                            )) {
                                if combined_motion { combined_motion_driver_rejected = true; }
                                else { late_motion_driver_rejected = true; }
                                shared.metrics.cursor_motion_driver_fallbacks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                if job.owners.deferred_cursor() {
                                    speculative_rejection = Some(ValidationBaseInvalidationReason::DeferredCursorExpired);
                                    return result;
                                }
                                return executor.submit_with_prepared_overlays(&job, updates,
                                    false, None, &[], None, None);
                            }
                        }
                        result
                    }));
                    let submit_returned_at = monotonic_now_ns();
                    // Keep diagnostic writes out of the submit critical path.
                    record_cursor_motion_freshness(&shared, motion_freshness);
                    use super::cursor_motion::AuthoritativeLatch;
                    use std::sync::atomic::Ordering;
                    match motion_decision {
                        Some(AuthoritativeLatch::Revoked) => {
                            shared.metrics.cursor_motion_claim_revoked.fetch_add(1, Ordering::Relaxed);
                        }
                        Some(AuthoritativeLatch::Unqualified | AuthoritativeLatch::Incompatible) => {
                            shared.metrics.cursor_motion_proof_blocks.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                    if motion_deadline_blocked {
                        shared.metrics.cursor_motion_deadline_blocks.fetch_add(1, Ordering::Relaxed);
                    }
                    if deltas_enabled {
                        match &result {
                            Ok(Ok(submission)) if submission.omitted_properties != 0 => {
                                shared.metrics.property_delta_omissions.fetch_add(
                                    u64::from(submission.omitted_properties),
                                    std::sync::atomic::Ordering::Relaxed,
                                );
                            }
                            Ok(Ok(_)) => {}
                            _ => {
                                let mut state =
                                    shared.state.lock().unwrap_or_else(|p| p.into_inner());
                                shared.invalidate_presentation_properties_locked(&mut state);
                            }
                        }
                    }
                    if !matches!(&result, Ok(Ok(_))) {
                        revalidate_cached_retry = cached_overlay_test;
                        overlay_test_key = None;
                        overlay_test_cache.clear();
                    }
                    if matches!(&result, Ok(Ok(_))) {
                        if let Some(proof) = job.owners.late_motion() {
                            use std::sync::atomic::Ordering;
                            shared.metrics.cursor_motion_latched.fetch_add(1, Ordering::Relaxed);
                            if combined_motion {
                                shared.metrics.cursor_motion_combined_latched.fetch_add(1, Ordering::Relaxed);
                            }
                            if proof.early {
                                shared.metrics.cursor_motion_preview_latched.fetch_add(1, Ordering::Relaxed);
                            } else {
                                shared.metrics.cursor_motion_authoritative_latched.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        executing.transfer_to_inflight(&job,
                            prepared_overlays.as_ref().expect("successful submit requires valid overlay writes"),
                            submit_returned_at, modern_color);
                    }
                    Some((submit_started_at, result, submit_returned_at))
                    }
                }
            };
            if let Some(reason) = speculative_rejection {
                shared.metrics.jobs_rejected.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                if !publish_terminal_sidecar_return(&shared,job.owners.primary_transaction_id(),CursorSidecarReturnReason::RequiredPrimaryTerminal) { return; }
                invalidate_queued_dependents(&shared,job.identity(),ValidationBaseInvalidationReason::PredecessorTerminal);
                if !publish_event(&shared,KmsWorkerEvent::ValidationBaseInvalidated {
                    expected:job.validation_base, job, established:None,
                    reason,
                }) { return; }
                break;
            }
            let Some((submit_started_at, submission, submit_returned_at)) = submission else {
                quiesce_with_jobs(&shared, vec![job]);
                return;
            };
            match submission {
                Ok(Ok(submission)) => {
                    if job.owners.cursor().is_some_and(|owner| owner.sidecar_id.is_some()) {
                        shared.metrics.cursor_fusion_submitted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if !job.overlay.is_unchanged() {
                            shared.metrics.cursor_fusion_with_overlays_submitted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    if let Some(key) = overlay_test_key.take() {
                        if key.context_matches(executor.overlay_test_color_revision()) {
                            overlay_test_cache.record_submission(key, job.token);
                        } else {
                            overlay_test_cache.clear();
                        }
                    }
                    if let KmsPrimaryUpdate::Framebuffer { in_fence, .. } = &mut job.primary {
                        // The ioctl has consumed the input-fence contract. The
                        // fence must not remain owned while waiting for the pageflip.
                        let _ = in_fence.take();
                    }
                    let submit_duration_ns = submit_returned_at.saturating_sub(submit_started_at);
                    shared
                        .metrics
                        .jobs_submitted
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    shared
                        .metrics
                        .submit_duration_ns_total
                        .fetch_add(submit_duration_ns, std::sync::atomic::Ordering::Relaxed);
                    shared
                        .metrics
                        .submit_duration_ns_max
                        .fetch_max(submit_duration_ns, std::sync::atomic::Ordering::Relaxed);
                    let queue_wait_ns = submit_started_at.saturating_sub(job.queued_at.get());
                    let fixed_timed_wake_lateness_ns = match job.presentation_timing {
                        KmsPresentationTiming::Fixed(_) if wait_armed => {
                            Some(actual_worker_wait_returned_at.saturating_sub(worker_wake_at))
                        }
                        KmsPresentationTiming::Fixed(_)
                        | KmsPresentationTiming::Variable { .. } => None,
                    };
                    let pre_submit_duration_ns =
                        pre_submit_completed_at.saturating_sub(pre_submit_started_at);
                    let dispatch_duration_ns =
                        submit_returned_at.saturating_sub(actual_worker_wait_returned_at);
                    // Queue residency remains upstream/readiness evidence. Only a job
                    // that acquired executable worker ownership by its planned wake gives
                    // the worker a fair chance to meet the dispatch deadline and may train
                    // the adaptive tail guard.
                    let binding_target = match (service_class, job.reservation) {
                        (
                            KmsServiceClass::CursorPlaneDelta,
                            FramePresentationReservation::Fixed(_),
                        ) => job.fixed_submit_window().is_some_and(|window| {
                            job.queued_at.get() <= window.commit_complete_deadline_ns()
                        }),
                        (_, FramePresentationReservation::Fixed(target)) => target.is_binding(),
                        (_, FramePresentationReservation::Variable(_))
                        | (
                            _,
                            FramePresentationReservation::DeferredO1(_)
                            | FramePresentationReservation::DeferredVrr(_),
                        ) => false,
                    };
                    let dequeued_before_planned_wake = dequeued_at.get() <= planned_worker_wake_at;
                    let dispatch_model = dispatch_models.model_mut(service_class);
                    if let Some(lateness_ns) = fixed_timed_wake_lateness_ns {
                        dispatch_model.record_fixed_timed_wake(lateness_ns);
                    }
                    dispatch_model.record_worker_service(
                        pre_submit_duration_ns,
                        submit_duration_ns,
                        dispatch_duration_ns,
                    );
                    let dispatch_tail = job.fixed_submit_window().map(|window| {
                        let fair_dispatch_chance = super::timing::dispatch_fairness(
                            binding_target,
                            dequeued_before_planned_wake,
                        );
                        let observation = dispatch_model.observe_submission_deadline(
                            window.commit_complete_deadline_ns(),
                            submit_returned_at,
                            binding_target,
                            dequeued_before_planned_wake,
                        );
                        debug_assert_eq!(observation.fair_dispatch_chance, fair_dispatch_chance);
                        shared.metrics.timing.record_dispatch_tail(observation);
                        observation
                    });
                    // Qualify actual KMS service, not queue residency or
                    // a frame which arrived too late for its planned wake.
                    if job.kind.is_primary()
                        && job.presentation_mode() == oblivion_one::compositor::OutputPresentationMode::Vsync
                        && let Some(target) = job.fixed_target().filter(|target| !target.estimated && target.is_binding())
                        && let Some(observation) = dispatch_tail.filter(|o| o.fair_dispatch_chance)
                    {
                        let interval = u64::try_from(target.refresh_interval.as_nanos()).unwrap_or(u64::MAX);
                        let (drain, recovery) = queue_pressure.observe(job.output_epoch.get(),
                            target.physical_claim().clock_generation, interval, submit_returned_at,
                            dispatch_duration_ns, observation.deadline_overrun_ns);
                        shared.metrics.timing.record_timing_pressure(job.output_epoch.get(), drain, recovery);
                    }
                    let dispatch_budget_ns = dispatch_model.dispatch_budget_ns();
                    let tail_guard_ns = dispatch_model.adaptive_tail_guard_ns();
                    let (published_budget, published_tail) = dispatch_models.publish_active_budget(
                        service_class, dispatch_budget_ns, tail_guard_ns);
                    shared.metrics.timing.record_service_class_dispatch(
                        service_class, job.output_epoch.get(), published_budget, published_tail,
                    );
                    let fixed_submission_budget_ns =
                        matches!(job.presentation_timing, KmsPresentationTiming::Fixed(_))
                            .then_some(dispatch_budget_ns);
                    let (fixed_deadline_ns, telemetry_present_ns) = match job.presentation_timing {
                        KmsPresentationTiming::Fixed(window) => (
                            Some(window.commit_complete_deadline_ns()),
                            Some(window.target_presentation_ns()),
                        ),
                        KmsPresentationTiming::Variable { .. } => {
                            (None, job.variable_preferred_present_ns())
                        }
                    };
                    shared.metrics.timing.record_submission(
                        planned_worker_wake_at,
                        actual_worker_wait_returned_at,
                        fixed_deadline_ns,
                        telemetry_present_ns,
                        submit_started_at,
                        submit_returned_at,
                        queue_wait_ns,
                        pre_submit_duration_ns,
                        submit_duration_ns,
                        dispatch_duration_ns,
                        dispatch_budget_ns,
                    );
                    shared
                        .metrics
                        .queue_wait_ns_total
                        .fetch_add(queue_wait_ns, std::sync::atomic::Ordering::Relaxed);
                    shared
                        .metrics
                        .queue_wait_ns_max
                        .fetch_max(queue_wait_ns, std::sync::atomic::Ordering::Relaxed);
                    let transaction_id = job.transaction_id;
                    let token = job.token;
                    let event = KmsWorkerEvent::Submitted {
                        ownership: KmsSubmittedOwnership {
                            job,
                            out_fence: submission.out_fence,
                            planned_worker_wake_at: MonotonicTimestampNs::new(
                                planned_worker_wake_at,
                            ),
                            actual_worker_wait_returned_at: MonotonicTimestampNs::new(
                                actual_worker_wait_returned_at,
                            ),
                            submit_started_at: MonotonicTimestampNs::new(submit_started_at),
                            submit_returned_at: MonotonicTimestampNs::new(submit_returned_at),
                            queue_residency_ns: queue_wait_ns,
                            submit_wake_lateness_ns: fixed_timed_wake_lateness_ns,
                            pre_submit_duration_ns,
                            ioctl_duration_ns: submit_duration_ns,
                            dispatch_duration_ns,
                            submission_budget_ns: fixed_submission_budget_ns,
                            dispatch_tail_observation: dispatch_tail,
                        },
                    };
                    if !publish_event(&shared, event) {
                        return;
                    }
                    if !wait_for_pageflip_or_quiesce(&shared, transaction_id, token) {
                        return;
                    }
                    break;
                }
                Ok(Err(failure)) if !revalidation_failed && failure.error.kind == AtomicKmsErrorKind::Busy => {
                    let busy_at = monotonic_now_ns();
                    dispatch_models.model_mut(service_class).note_busy(busy_at);
                    shared.metrics.timing.record_optional_congestion(job.output_epoch.get(), busy_at);
                    shared
                        .metrics
                        .busy_deferrals
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if retries >= 2 {
                        if !publish_terminal_sidecar_return(
                            &shared,
                            job.owners.primary_transaction_id(),
                            CursorSidecarReturnReason::RequiredPrimaryTerminal,
                        ) {
                            return;
                        }
                        invalidate_queued_dependents(
                            &shared,
                            job.identity(),
                            ValidationBaseInvalidationReason::PredecessorTerminal,
                        );
                        if !publish_event(
                            &shared,
                            KmsWorkerEvent::BusyExhausted {
                                job,
                                error: failure.error,
                            },
                        ) {
                            return;
                        }
                        shared
                            .metrics
                            .busy_exhausted
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        shared
                            .metrics
                            .jobs_rejected
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                    retries += 1;
                    if matches!(
                        &job.primary,
                        KmsPrimaryUpdate::Framebuffer {
                            in_fence: Some(_),
                            ..
                        }
                    ) {
                        shared
                            .metrics
                            .input_fence_retry_attempts
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        shared
                            .metrics
                            .input_fence_retry_preserved
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    shared
                        .metrics
                        .busy_retries
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let delay = if retries == 1 {
                        Duration::from_micros(100)
                    } else {
                        Duration::from_micros(400)
                    };
                    let retry_not_before_ns = retry_wake_at(
                        monotonic_now_ns(),
                        u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX),
                        job.reservation.overlap_context().map(|context| context.expires_at.get()),
                    );
                    if !publish_event(
                        &shared,
                        KmsWorkerEvent::BusyDeferred {
                            bundle: job.identity(),
                            transaction_id: job.transaction_id,
                            token: job.token,
                            retry: retries,
                            retry_not_before_ns,
                        },
                    ) {
                        retain_fatal_job(&shared, job, false);
                        return;
                    }
                    if wait_until_or_quiesce(&shared, retry_not_before_ns).is_none() {
                        quiesce_with_jobs(&shared, vec![job]);
                        return;
                    }
                }
                Ok(Err(failure)) => {
                    shared
                        .metrics
                        .jobs_rejected
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if !publish_terminal_sidecar_return(
                        &shared,
                        job.owners.primary_transaction_id(),
                        CursorSidecarReturnReason::RequiredPrimaryTerminal,
                    ) {
                        return;
                    }
                    invalidate_queued_dependents(
                        &shared,
                        job.identity(),
                        ValidationBaseInvalidationReason::PredecessorTerminal,
                    );
                    let event = if revalidation_failed {
                        KmsWorkerEvent::TestRejected { job, error: failure.error }
                    } else {
                        KmsWorkerEvent::SubmitRejected { job, error: failure.error }
                    };
                    if !publish_event(&shared, event) {
                        return;
                    }
                    break;
                }
                Err(_) => {
                    retain_fatal_job(&shared, job, true);
                    mark_fatal(&shared, KmsWorkerFatalReason::Panic, true);
                    return;
                }
            }
        }
    }
}

/// Whether held primary and direct commits wait for their submit window
/// (late latch), go out as soon as eligible, or use bounded adaptive holding
/// (the default).
/// Holding them let the freshest cursor sidecar ride along, but on NVIDIA
/// held credit-2 commits missed their vblank ~1.3% of the time under light
/// load, whatever their distance to it, while the same commits sent when
/// eligible missed none (trace 20261030-115636: 71 late frames vs 6, and
/// those 6 were late renders). Runtime switchable through
/// `astreactl presentation set held=...`; cursor deltas always late latch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeldCommitPolicy {
    Immediate = 0,
    LateLatch = 1,
    Adaptive = 2,
}

impl HeldCommitPolicy {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::LateLatch => "late_latch",
            Self::Adaptive => "adaptive",
        }
    }
}

fn reactive_cursor_latch_policy() -> &'static std::sync::atomic::AtomicBool {
    static ENABLED: std::sync::OnceLock<std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();
    ENABLED.get_or_init(|| std::sync::atomic::AtomicBool::new(
        std::env::var_os("TYPHON_KMS_REACTIVE_CURSOR_LATCH").is_some_and(|v| v == "1")))
}

pub(crate) fn reactive_cursor_latch_enabled() -> bool {
    reactive_cursor_latch_policy().load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn set_reactive_cursor_latch(enabled: bool) {
    reactive_cursor_latch_policy().store(enabled, std::sync::atomic::Ordering::Relaxed);
}

static HELD_COMMIT_POLICY: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(HeldCommitPolicy::Adaptive as u8);

pub(crate) fn set_held_commit_policy(policy: HeldCommitPolicy) {
    HELD_COMMIT_POLICY.store(policy as u8, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn held_commit_policy() -> HeldCommitPolicy {
    match HELD_COMMIT_POLICY.load(std::sync::atomic::Ordering::Relaxed) {
        1 => HeldCommitPolicy::LateLatch,
        2 => HeldCommitPolicy::Adaptive,
        _ => HeldCommitPolicy::Immediate,
    }
}

// A speculative job must return to validation as soon as its lease expires,
// even if a normal EBUSY backoff would sleep longer.
fn overlay_subset_retry_fits(now: u64, deadline: u64, test_ns: u64, dispatch_ns: u64) -> bool {
    // Reserve two additional tests at twice the observed cost, and twice
    // the learned dispatch tail. Saturation must never create fictitious slack.
    now < deadline
        && deadline - now >= test_ns.max(100_000).saturating_mul(4)
            .saturating_add(dispatch_ns.saturating_mul(2))
}

#[test]
fn overlay_subset_retry_respects_measured_cost_and_deadline() {
    assert!(overlay_subset_retry_fits(1_000_000, 2_000_000, 100_000, 300_000));
    assert!(!overlay_subset_retry_fits(1_000_001, 2_000_000, 100_000, 300_000));
    assert!(!overlay_subset_retry_fits(1, 2, u64::MAX, u64::MAX));
    assert!(!overlay_subset_retry_fits(2, 2, 0, 0));
}

fn retry_wake_at(now_ns: u64, delay_ns: u64, expiry_ns: Option<u64>) -> u64 {
    let normal = now_ns.saturating_add(delay_ns);
    expiry_ns.map_or(normal, |expiry| normal.min(expiry.saturating_add(1).max(now_ns)))
}

// Adaptive mode only holds a qualified primary for a bounded interval
// and reserves twice the learned dispatch budget.
fn adaptive_held_wake(
    timing: KmsPresentationTiming,
    service_class: KmsServiceClass,
    qualified: bool,
    dispatch_budget_ns: u64,
) -> u64 {
    if service_class == KmsServiceClass::CursorPlaneDelta {
        return timing.worker_wake_at_ns();
    }
    let earliest = timing.earliest_submit_ns();
    let Some(window) = timing.fixed_submit_window() else { return earliest; };
    if !qualified || service_class != KmsServiceClass::Primary {
        return earliest;
    }
    let latest_safe = window.commit_complete_deadline_ns()
        .saturating_sub(dispatch_budget_ns.saturating_mul(2));
    earliest.max(latest_safe.min(window.worker_wake_at_ns()).min(earliest.saturating_add(250_000)))
}

fn held_wake_at(
    job: &KmsCommitJob,
    service_class: KmsServiceClass,
    model: &super::timing::KmsWorkerDispatchModel,
) -> u64 {
    match held_commit_policy() {
        HeldCommitPolicy::Immediate => held_wake_at_with(&job.presentation_timing, service_class, false),
        HeldCommitPolicy::LateLatch => held_wake_at_with(&job.presentation_timing, service_class, true),
        HeldCommitPolicy::Adaptive => {
            let qualified = job.presentation_mode() == oblivion_one::compositor::OutputPresentationMode::Vsync
                && job.reason() != Some(PresentationTargetReason::ReactiveDouble)
                && job.test_policy.effective() != KmsTestOnlyPolicy::Required
                && model.adaptive_tail_guard_ns() == 0
                && !model.is_congested_at(monotonic_now_ns())
                && model.has_warm_dispatch_history();
            // Do not perform percentile selection for noneligible jobs.
            let budget_ns = if qualified && service_class == KmsServiceClass::Primary {
                model.dispatch_budget_ns()
            } else {
                0
            };
            adaptive_held_wake(job.presentation_timing, service_class, qualified, budget_ns)
        }
    }
}

fn fence_adjusted_held_wake(job: &KmsCommitJob, class: KmsServiceClass,
    policy: HeldCommitPolicy, normal_wake: u64) -> u64 {
    if policy != HeldCommitPolicy::Adaptive || class != KmsServiceClass::Primary
        || !matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. })
        || job.presentation_timing.fixed_submit_window().is_none()
        || job.presentation_mode() != oblivion_one::compositor::OutputPresentationMode::Vsync
        || !matches!(job.primary, KmsPrimaryUpdate::Framebuffer { in_fence: Some(_), .. })
    { return normal_wake; }
    let earliest = job.presentation_timing.earliest_submit_ns();
    if normal_wake > earliest && job.fence_completion_prediction_ns.is_some_and(|at| at >= normal_wake) {
        earliest
    } else { normal_wake }
}

pub(super) fn held_wake_at_with(
    timing: &KmsPresentationTiming,
    service_class: KmsServiceClass,
    late_latch: bool,
) -> u64 {
    match timing {
        KmsPresentationTiming::Fixed(window)
            if service_class != KmsServiceClass::CursorPlaneDelta && !late_latch =>
        {
            window.earliest_submit_ns()
        }
        _ => timing.worker_wake_at_ns(),
    }
}

pub(super) fn worker_wait_is_armed(
    target_reason: PresentationTargetReason,
    planned_worker_wake_at: u64,
    now_ns: u64,
) -> bool {
    target_reason != PresentationTargetReason::ReactiveDouble && planned_worker_wake_at > now_ns
}

#[derive(Debug)]
struct ExecutingKmsJob {
    job: KmsCommitJob,
    direct_candidate: Option<DirectScanoutCandidateKey>,
    dequeued_at: MonotonicTimestampNs,
}

#[derive(Debug)]
enum WorkerWork {
    Job(ExecutingKmsJob),
    PrimaryGeometryProbe(KmsPrimaryGeometryProbe),
}

fn run_primary_geometry_probe(
    shared: &Arc<WorkerShared>,
    executor: &Arc<dyn KmsCommitExecutor>,
    probe: KmsPrimaryGeometryProbe,
) {
    let result = {
        let _submit_gate = shared
            .submit_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(state.lifecycle, KmsWorkerLifecycle::Running)
            && state.primary_geometry_probe_executing
            && state.phase == KmsWorkerPhase::TestOnly
            && !state.executing
            && state.inflight.is_none()
            && state.queued.is_none()
            && state.reserved_count() == 0
            && state.cursor_sidecar.pending().is_none()
        {
            drop(state);
            executor
                .test_primary_geometry(probe.framebuffer, probe.geometry, probe.content_type)
                .map_err(|failure| failure.error)
        } else {
            Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Busy,
                "KMS presentation work took priority before the diagnostic geometry probe",
            ))
        }
    };
    let mut state = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.primary_geometry_probe_executing = false;
    if matches!(state.phase, KmsWorkerPhase::TestOnly) && !state.executing {
        state.phase = KmsWorkerPhase::Idle;
    }
    drop(state);
    let _ = probe.response.send(result);
    shared.wake_work();
}

fn take_next_work(shared: &Arc<WorkerShared>) -> Option<WorkerWork> {
    let mut state = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        if matches!(
            state.lifecycle,
            KmsWorkerLifecycle::Fatal | KmsWorkerLifecycle::Stopped
        ) {
            return None;
        }
        if matches!(
            state.lifecycle,
            KmsWorkerLifecycle::Quiescing
                | KmsWorkerLifecycle::ShutdownQuiescing
                | KmsWorkerLifecycle::ShutdownAbandoning
        ) {
            shared.state.close_publication(&mut state, KmsWorkerLifecycle::Stopped);
            let returned_jobs = state.queued.take().into_iter().collect();
            let returned_sidecar = state.cursor_sidecar.take();
            state.primary_geometry_probe.take();
            state.lifecycle = KmsWorkerLifecycle::Stopped;
            drop(state);
            publish_event(
                shared,
                KmsWorkerEvent::Quiesced {
                    returned_jobs,
                    returned_sidecar,
                },
            );
            return None;
        }
        if state.primary_geometry_probe.is_some() {
            let idle = state.queued.is_none()
                && state.reserved_count() == 0
                && !state.executing
                && state.inflight.is_none()
                && state.phase == KmsWorkerPhase::Idle
                && state.cursor_sidecar.pending().is_none();
            if idle {
                let probe = state
                    .primary_geometry_probe
                    .take()
                    .expect("primary geometry probe remains queued");
                state.primary_geometry_probe_executing = true;
                state.phase = KmsWorkerPhase::TestOnly;
                return Some(WorkerWork::PrimaryGeometryProbe(probe));
            }
            let probe = state
                .primary_geometry_probe
                .take()
                .expect("primary geometry probe remains queued");
            drop(state);
            let _ = probe.response.send(Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Busy,
                "KMS state became busy before the diagnostic geometry probe",
            )));
            state = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            continue;
        }
        if state.inflight.is_none()
            && let Some(front) = state.queued.as_ref()
        {
            match WorkerShared::validation_base_disposition(&state, front.validation_base) {
                ValidationBaseDisposition::Wait => {
                    drop(state);
                    std::thread::park();
                    state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                    continue;
                }
                ValidationBaseDisposition::Invalidated => {
                    let job = state.queued.take().expect("front job still queued");
                    let expected = job.validation_base;
                    let established = state.established_base;
                    let reason = match expected {
                        KmsValidationBase::Presented { .. } => {
                            ValidationBaseInvalidationReason::PresentedRevisionChanged
                        }
                        KmsValidationBase::Predecessor(_) => {
                            ValidationBaseInvalidationReason::PredecessorTerminal
                        }
                    };
                    drop(state);
                    if !publish_event(
                        shared,
                        KmsWorkerEvent::ValidationBaseInvalidated {
                            job,
                            expected,
                            established: established.map(Box::new),
                            reason,
                        },
                    ) {
                        return None;
                    }
                    state = shared
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    continue;
                }
                ValidationBaseDisposition::Ready => {}
            }
            let job = state.queued.take().expect("front job still queued");
            let dequeued_at = MonotonicTimestampNs::new(monotonic_now_ns());
            let direct_candidate = job.direct_primary_lease.as_ref().map(|lease| lease.key());
            debug_assert!(!state.executing);
            state.executing = true;
            state.executing_direct_content_key = direct_candidate;
            state.executing_primary_transaction_id = job.owners.primary_transaction_id();
            state.executing_bundle_identity = Some(job.identity());
            state.executing_overlay = if state.overlay_cursor_fusion_enabled {
                WorkerShared::overlay_cursor_carrier_for_job(&job).map(|mut carrier| {
                    carrier.phase = AttachablePrimaryPhase::DequeuedWaitingPredecessor;
                    carrier
                })
            } else { None };
            state.executing_primary = if job.kind.is_primary()
                && matches!(job.primary, KmsPrimaryUpdate::Framebuffer { .. })
                && !job.presentation_mode().is_async()
            {
                match job.reservation {
                    FramePresentationReservation::Fixed(target) => job
                        .owners
                        .primary_transaction_id()
                        .map(|transaction_id| AttachablePrimary {
                            transaction_id,
                            bundle_identity: job.identity(),
                            cursor_revision: job.owners.cursor().map(|owner| owner.revision),
                            validation_base: job.validation_base,
                            output_generation: job.output_epoch.get(),
                            crtc_id: job.crtc_id,
                            target,
                            phase: AttachablePrimaryPhase::DequeuedWaitingPredecessor,
                        }),
                    FramePresentationReservation::Variable(_)
                    | FramePresentationReservation::DeferredO1(_)
                    | FramePresentationReservation::DeferredVrr(_) => None,
                }
            } else {
                None
            };
            state.phase = KmsWorkerPhase::DequeuedWaitingPredecessor;
            return Some(WorkerWork::Job(ExecutingKmsJob {
                job,
                direct_candidate,
                dequeued_at,
            }));
        }
        drop(state);
        std::thread::park();
        state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
    }
}

fn wait_for_pageflip_or_quiesce(
    shared: &Arc<WorkerShared>,
    transaction_id: OutputTransactionId,
    token: PageFlipToken,
) -> bool {
    let mut state = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut timeout_reported = false;
    loop {
        if matches!(state.lifecycle, KmsWorkerLifecycle::Fatal | KmsWorkerLifecycle::Stopped) {
            return false;
        }
        if matches!(state.lifecycle, KmsWorkerLifecycle::Quiescing)
            || matches!(
                state.lifecycle,
                KmsWorkerLifecycle::ShutdownQuiescing | KmsWorkerLifecycle::ShutdownAbandoning
            ) && state.inflight.is_none()
        {
            shared.state.close_publication(&mut state, KmsWorkerLifecycle::Stopped);
            let returned_jobs = state.queued.take().into_iter().collect();
            let returned_sidecar = state.cursor_sidecar.take();
            state.lifecycle = KmsWorkerLifecycle::Stopped;
            drop(state);
            publish_event(
                shared,
                KmsWorkerEvent::Quiesced {
                    returned_jobs,
                    returned_sidecar,
                },
            );
            return false;
        }
        if state.inflight.is_none() {
            return true;
        }
        let timed_out = if timeout_reported {
            state = shared
                .work_wakeup
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            false
        } else {
            let Some(timeout_deadline_ns) = state
                .inflight
                .filter(|inflight| inflight.token == token)
                .map(|inflight| {
                    inflight
                        .submit_returned_at_ns
                        .saturating_add(PAGEFLIP_TIMEOUT_NS)
                })
            else {
                continue;
            };
            let now_ns = monotonic_now_ns();
            if now_ns >= timeout_deadline_ns {
                true
            } else {
                let (next, timeout) = shared
                    .work_wakeup
                    .wait_timeout(
                        state,
                        Duration::from_nanos(timeout_deadline_ns.saturating_sub(now_ns)),
                    )
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
                timeout.timed_out()
            }
        };
        let timed_out_bundle = (timed_out && !timeout_reported)
            .then(|| state.inflight.filter(|inflight| inflight.token == token))
            .flatten()
            .map(|inflight| inflight.bundle);
        if let Some(bundle) = timed_out_bundle {
            timeout_reported = true;
            drop(state);
            if !publish_event(
                shared,
                KmsWorkerEvent::PageflipTimeout {
                    bundle,
                    transaction_id,
                    token,
                    detected_at: monotonic_now_ns(),
                },
            ) {
                return false;
            }
            shared
                .metrics
                .pageflip_timeouts
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            state = shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

/// Only the adaptive, optional hold may finish on render readiness.
/// The physical not-before bound and explicit LateLatch policy are unchanged.
/// In particular, a fence that remains pending is still transferred to DRM
/// at the planned wake; userspace never extends the KMS deadline.
fn wait_for_job_wake(
    shared: &Arc<WorkerShared>,
    job: &KmsCommitJob,
    class: KmsServiceClass,
    deadline_ns: u64,
) -> Option<u64> {
    let earliest = job.presentation_timing.earliest_submit_ns();
    if held_commit_policy() == HeldCommitPolicy::Adaptive
        && class == KmsServiceClass::Primary
        && job.presentation_mode() == oblivion_one::compositor::OutputPresentationMode::Vsync
        && deadline_ns > earliest
        && deadline_ns - earliest <= 250_000
        && let KmsPrimaryUpdate::Framebuffer { in_fence: Some(fence), .. } = &job.primary
        && shared.deadline_cancel_fd.is_some()
    {
        wait_until_or_quiesce(shared, earliest)?;
        return wait_for_fence_or_deadline(shared, fence, deadline_ns);
    }
    wait_until_or_quiesce(shared, deadline_ns)
}

fn wait_for_fence_or_deadline(
    shared: &Arc<WorkerShared>,
    fence: &OwnedFd,
    deadline_ns: u64,
) -> Option<u64> {
    let Some(cancel) = &shared.deadline_cancel_fd else {
        return wait_until_or_quiesce(shared, deadline_ns);
    };
    loop {
        let now = monotonic_now_ns();
        if now >= deadline_ns {
            return wait_until_or_quiesce(shared, now);
        }
        let duration = Duration::from_nanos(deadline_ns - now);
        let timeout = libc::timespec {
            tv_sec: duration.as_secs() as libc::time_t,
            tv_nsec: duration.subsec_nanos() as libc::c_long,
        };
        let mut fds = [
            libc::pollfd { fd: cancel.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: fence.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: both descriptors remain owned for the call and the two
        // pollfd entries and timeout are valid for their entire lifetime.
        let result = unsafe {
            libc::ppoll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, &timeout, std::ptr::null())
        };
        if result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if result > 0 && fds[0].revents != 0 {
            // The lifecycle remains authoritative, not the notification.
            return wait_until_or_quiesce(shared, deadline_ns);
        }
        use oblivion_one::native::sync_file::FenceReadiness;
        use std::sync::atomic::Ordering;
        let readiness = FenceReadiness::from_poll_events(fds[1].revents);
        if result > 0 && readiness == FenceReadiness::Readable {
            shared.metrics.fence_hold_ready.fetch_add(1, Ordering::Relaxed);
            return wait_until_or_quiesce(shared, monotonic_now_ns());
        }
        if result == 0 {
            shared.metrics.fence_hold_timeout.fetch_add(1, Ordering::Relaxed);
        } else {
            shared.metrics.fence_hold_unqualified.fetch_add(1, Ordering::Relaxed);
        }
        // Timeout, bad/failed fence, or unsupported poll: preserve the
        // previous timed submission contract and let DRM handle the fence.
        return wait_until_or_quiesce(shared, deadline_ns);
    }
}

// Sleeps until `deadline_ns` or a lifecycle exit. It waits on the dedicated
// `deadline_wakeup` condvar, so queue traffic, cursor sidecar offers and
// pageflip notifications (all on `work_wakeup`) cannot wake it. Every writer
// of the exit lifecycles notifies `deadline_wakeup`: `request_quiesce`,
// `begin_shutdown_quiesce` and `force_shutdown_abandon` in queue.rs.
fn wait_until_or_quiesce(shared: &Arc<WorkerShared>, deadline_ns: u64) -> Option<u64> {
    let mut state = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut resumed = false;
    loop {
        if matches!(
            state.lifecycle,
            KmsWorkerLifecycle::Quiescing
                | KmsWorkerLifecycle::ShutdownQuiescing
                | KmsWorkerLifecycle::ShutdownAbandoning
        ) {
            return None;
        }
        let now = monotonic_now_ns();
        if now >= deadline_ns {
            return Some(now);
        }
        if resumed {
            // Woke before the deadline without a lifecycle exit (for example a
            // spurious condvar return or a Fatal notification): sleep again.
            shared
                .metrics
                .deadline_wait_spurious_wakeups
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let wait = Duration::from_nanos(deadline_ns - now);
        let (next, _) = shared
            .deadline_wakeup
            .wait_timeout(state, wait)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state = next;
        resumed = true;
    }
}

fn quiesce_with_jobs(shared: &Arc<WorkerShared>, mut returned_jobs: Vec<KmsCommitJob>) {
    let mut state = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    shared.state.close_publication(&mut state, KmsWorkerLifecycle::Stopped);
    returned_jobs.extend(state.queued.take().into_iter());
    let returned_sidecar = state.cursor_sidecar.take();
    state.lifecycle = KmsWorkerLifecycle::Stopped;
    drop(state);
    publish_event(
        shared,
        KmsWorkerEvent::Quiesced {
            returned_jobs,
            returned_sidecar,
        },
    );
}

fn publish_event(shared: &Arc<WorkerShared>, event: KmsWorkerEvent) -> bool {
    let uncertain_submit = matches!(&event, KmsWorkerEvent::Submitted { .. });
    // The queue is authoritative; eventfd only wakes the reactor and must not
    // become a completion-consumer backpressure boundary.
    let mut results = shared
        .results
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let needs_notification = results.is_empty();
    let capacity = results.capacity();
    results.push_back(event);
    if results.capacity() != capacity {
        shared.metrics.result_queue_growths.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    // Empty-to-nonempty publication and the eventfd write share the
    // consumer's lock. One readable notification covers the entire batch.
    if !needs_notification {
        shared
            .metrics
            .eventfd_coalesced
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    let notification = notify_eventfd(&shared.result_fd);
    if notification.is_ok() {
        shared
            .metrics
            .eventfd_writes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    drop(results);
    shared
        .metrics
        .eventfd_notification_failures
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    mark_fatal(
        shared,
        KmsWorkerFatalReason::EventNotification,
        uncertain_submit,
    );
    false
}

fn retain_fatal_job(shared: &Arc<WorkerShared>, job: KmsCommitJob, uncertain_submit: bool) {
    shared
        .fatal_jobs
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(KmsWorkerFatalJob {
            job,
            uncertain_submit,
        });
}

fn mark_fatal(shared: &Arc<WorkerShared>, reason: KmsWorkerFatalReason, uncertain_submit: bool) {
    let mut state = shared
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if matches!(state.lifecycle, KmsWorkerLifecycle::Fatal) {
        return;
    }
    shared.state.close_publication(&mut state, KmsWorkerLifecycle::Fatal);
    let queued_jobs = state.queued.take().into_iter().collect::<Vec<_>>();
    let pending_probe = state.primary_geometry_probe.take();
    state.primary_geometry_probe_executing = false;
    state.lifecycle = KmsWorkerLifecycle::Fatal;
    drop(state);
    // Fatal is not a deadline-sleep exit (wait_until_or_quiesce keeps its
    // quiescing-only exit set), so this only keeps the notification invariant
    // for every lifecycle writer.
    shared.deadline_wakeup.notify_all();
    if let Some(probe) = pending_probe {
        let _ = probe.response.send(Err(AtomicKmsError::new(
            AtomicKmsErrorKind::DeviceLost,
            "KMS worker stopped before the diagnostic geometry probe",
        )));
    }
    if !queued_jobs.is_empty() {
        let mut fatal_jobs = shared
            .fatal_jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        fatal_jobs.extend(queued_jobs.into_iter().map(|job| KmsWorkerFatalJob {
            job,
            uncertain_submit: false,
        }));
    }
    shared.fatal_reason_code.store(
        match reason {
            KmsWorkerFatalReason::Panic => 1,
            KmsWorkerFatalReason::EventNotification => 2,
        },
        std::sync::atomic::Ordering::Release,
    );
    shared
        .metrics
        .fatal_events
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Fatal publication follows the same lossless queue path. In particular,
    // a fatal marker must not wait behind earlier undrained completions.
    let mut results = shared
        .results
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    results.push_back(KmsWorkerEvent::Fatal {
        reason,
        uncertain_submit,
    });
    if let Err(error) = notify_eventfd(&shared.result_fd) {
        // The shared fatal state is authoritative when the notification fd
        // itself is unavailable; this write is only a best-effort wake.
        eprintln!("native KMS worker: fatal-state notification failed: {error}");
    } else {
        shared
            .metrics
            .eventfd_writes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    drop(results);
    shared.wake_work();
}

pub(super) fn monotonic_now_ns() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } < 0 {
        return u64::MAX;
    }
    (time.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(time.tv_nsec as u64)
}

#[cfg(test)]
mod scaled_primary_probe_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ProbeExecutor {
        probes: AtomicUsize,
        submits: AtomicUsize,
        reject_probe: bool,
    }

    impl KmsCommitExecutor for ProbeExecutor {
        fn test_primary_geometry(
            &self,
            _framebuffer: FramebufferId,
            _geometry: AtomicPlaneGeometry,
            _content_type: DrmContentType,
        ) -> Result<(), KmsWorkerSubmitFailure> {
            self.probes.fetch_add(1, Ordering::Relaxed);
            if self.reject_probe {
                Err(KmsWorkerSubmitFailure::new(
                    AtomicKmsErrorKind::TestOnlyRejected,
                    "test geometry rejected",
                ))
            } else {
                Ok(())
            }
        }

        fn submit(
            &self,
            _job: &KmsCommitJob,
        ) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
            self.submits.fetch_add(1, Ordering::Relaxed);
            Err(KmsWorkerSubmitFailure::new(
                AtomicKmsErrorKind::Unsupported,
                "real submits are not expected in this probe test",
            ))
        }
    }

    fn request(handle: &KmsCommitWorkerHandle) -> Option<Result<(), AtomicKmsError>> {
        handle
            .queue_primary_geometry_test_if_idle(
                FramebufferId::new(9).unwrap(),
                AtomicPlaneGeometry::full_source_to_output(1600, 900, 1920, 1080).unwrap(),
                DrmContentType::Graphics,
            )?
            .recv_timeout(Duration::from_secs(1))
            .ok()
    }

    #[test]
    fn eventfd_coalesces_result_bursts_and_rearms_after_atomic_drain() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let handle = KmsCommitWorkerHandle {
            shared: shared.clone(),
            join: Mutex::new(None),
        };
        for _ in 0..32 {
            assert!(publish_event(
                &shared,
                KmsWorkerEvent::Quiesced {
                    returned_jobs: Vec::new(),
                    returned_sidecar: None
                }
            ));
        }
        let snapshot = shared.metrics.snapshot();
        assert_eq!(snapshot.eventfd_writes, 1);
        assert_eq!(snapshot.eventfd_coalesced, 31);
        assert_eq!(handle.drain_notified_events().unwrap().len(), 32);
        assert!(handle.drain_notified_events().unwrap().is_empty());
        assert!(publish_event(
            &shared,
            KmsWorkerEvent::Quiesced {
                returned_jobs: Vec::new(),
                returned_sidecar: None
            }
        ));
        assert_eq!(shared.metrics.snapshot().eventfd_writes, 2);
        assert_eq!(handle.drain_notified_events().unwrap().len(), 1);
    }

    #[test]
    fn contended_enqueue_wakes_idle_worker_and_submits_exactly_once() {
        let executor = Arc::new(crate::native_output::kms_worker::tests::ScriptedExecutor {
            outcomes: Mutex::new(std::collections::VecDeque::from([Ok(())])),
            submitted: Mutex::new(Vec::new()),
        });
        let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
        let job = crate::native_output::kms_worker::tests::test_job(8901);
        let identity = job.identity();
        let transaction = job.transaction_id;
        let permit = crate::native_output::kms_worker::tests::reserve_for_test(&handle, job.kind);
        let state = handle.shared.state.lock().unwrap();
        permit.enqueue(job).unwrap();
        assert_eq!(state.reserved_count(), 1);
        drop(state);
        let deadline = Instant::now() + Duration::from_secs(1);
        while executor.submitted.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        crate::native_output::kms_worker::tests::wait_for_inflight(&handle);
        handle.ack_pageflip_identity(identity, transaction).unwrap();
        handle.request_quiesce();
        handle.join().unwrap();
        assert_eq!(*executor.submitted.lock().unwrap(), vec![8901]);
        assert_eq!(handle.metrics_snapshot().timing.deferred_publish.count, 1);
    }

    #[test]
    fn authoritative_motion_reaches_worker_submission_and_exact_ack() {
        use super::super::tests::{reserve_for_test, wait_for_fence_event, ScriptedExecutor};
        let executor = Arc::new(ScriptedExecutor {
            outcomes: Mutex::new(std::collections::VecDeque::from([Ok(())])),
            submitted: Mutex::new(Vec::new()),
        });
        let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
        let (job, latest) = super::super::cursor_motion::tests::qualified_job();
        let identity = job.identity();
        let tx = job.transaction_id;
        let descriptor = job.owners.cursor().unwrap().transaction.clone();
        let pause = handle.pause_after_freeze_for_test();
        reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
        pause.wait_until_selected();
        handle.shared.cursor_motion.publish(Some(latest));
        pause.release();
        let events = wait_for_fence_event(&handle, identity.token.get(),
            |event| matches!(event, KmsWorkerEvent::Submitted { .. }));
        let ownership = events.iter().find_map(|event| match event {
            KmsWorkerEvent::Submitted { ownership } => Some(ownership), _ => None,
        }).unwrap();
        assert_eq!(ownership.job.identity(), identity);
        assert_eq!(ownership.job.cursor, KmsCursorUpdate::Set(latest.state));
        assert!(ownership.job.validate_submitted_against(&descriptor).is_ok());
        assert_eq!(ownership.job.owners.cursor().unwrap().revision, latest.revision);
        assert_eq!(handle.metrics_snapshot().cursor_motion_authoritative_latched, 1);
        handle.ack_pageflip_identity(identity, tx).unwrap();
        handle.request_quiesce();
        handle.join().unwrap();
        assert_eq!(*executor.submitted.lock().unwrap(), vec![identity.token.get()]);
    }

    #[test]
    fn reusable_result_batch_preserves_notification_and_capacity() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let handle = KmsCommitWorkerHandle {
            shared: shared.clone(),
            join: Mutex::new(None),
        };
        let mut batch = super::super::queue::new_worker_event_batch();
        assert_eq!(shared.results.lock().unwrap().capacity(), batch.capacity());
        for _ in 0..4 {
            assert!(publish_event(&shared, KmsWorkerEvent::Quiesced {
                returned_jobs: Vec::new(),
                returned_sidecar: None,
            }));
        }
        handle.drain_notified_events_into(&mut batch).unwrap();
        assert_eq!(batch.len(), 4);
        assert!(handle.drain_notified_events_into(&mut batch).is_err());
        batch.clear();
        let capacity = batch.capacity();
        handle.drain_notified_events_into(&mut batch).unwrap();
        assert_eq!(batch.capacity(), capacity);
        assert!(batch.is_empty());
        for _ in 0..4 {
            assert!(publish_event(&shared, KmsWorkerEvent::Quiesced {
                returned_jobs: Vec::new(),
                returned_sidecar: None,
            }));
        }
        handle.drain_notified_events_into(&mut batch).unwrap();
        assert_eq!(batch.len(), 4);
        assert_eq!(shared.metrics.snapshot().eventfd_writes, 2);
        assert_eq!(shared.metrics.snapshot().eventfd_coalesced, 6);
        assert_eq!(shared.metrics.snapshot().result_queue_growths, 0);
        batch.clear();
        // Bursts exceeding the normal capacity keep every owner in FIFO
        // order; the exceptional growth is observable instead of silent.
        for retry in 0..12u8 {
            let job = crate::native_output::kms_worker::tests::test_job(9000 + u64::from(retry));
            assert!(publish_event(&shared, KmsWorkerEvent::BusyDeferred {
                bundle: job.identity(), transaction_id: job.transaction_id,
                token: job.token, retry, retry_not_before_ns: 0,
            }));
        }
        handle.drain_notified_events_into(&mut batch).unwrap();
        assert_eq!(batch.len(), 12);
        for (index, event) in batch.drain(..).enumerate() {
            assert!(matches!(event, KmsWorkerEvent::BusyDeferred { retry, .. } if usize::from(retry) == index));
        }
        assert!(shared.metrics.snapshot().result_queue_growths > 0);
    }

    #[test]
    fn worker_instance_identity_is_unique_and_stable() {
        let first = WorkerShared::new(create_eventfd().unwrap());
        let second = WorkerShared::new(create_eventfd().unwrap());
        assert_ne!(first.instance, second.instance);
        assert_eq!(first.instance.process_id, std::process::id());
        assert_ne!(first.instance.serial, second.instance.serial);
        let handle = KmsCommitWorkerHandle {
            shared: Arc::new(first),
            join: Mutex::new(None),
        };
        let id = handle.instance_identity();
        assert_eq!(id, handle.instance_identity());
        assert_ne!(id.2, second.instance.serial);
    }

    #[test]
    fn multi_worker_admission_saturation_keeps_independent_credits() {
        use std::sync::{Barrier, atomic::{AtomicUsize, Ordering}};
        const WORKERS: usize = 4;
        const CONTENDERS: usize = 4;
        const ROUNDS: usize = 128;
        let workers: [Arc<WorkerShared>; WORKERS] =
            std::array::from_fn(|_| Arc::new(WorkerShared::new(create_eventfd().unwrap())));
        let wins: [AtomicUsize; WORKERS] = std::array::from_fn(|_| AtomicUsize::new(0));
        let start = Barrier::new(WORKERS * CONTENDERS);
        let admitted = Barrier::new(WORKERS * CONTENDERS);
        let released = Barrier::new(WORKERS * CONTENDERS);
        std::thread::scope(|scope| {
            for (worker, wins) in workers.iter().zip(&wins) {
                for _ in 0..CONTENDERS {
                    let (start, admitted, released) = (&start, &admitted, &released);
                    scope.spawn(move || {
                        for _ in 0..ROUNDS {
                            start.wait();
                            let permit = match worker.try_reserve() {
                                Ok(permit) => { wins.fetch_add(1, Ordering::Relaxed); Some(permit) }
                                Err(KmsWorkerAdmissionError::AdmissionContention | KmsWorkerAdmissionError::QueueFull) => None,
                                Err(error) => panic!("unexpected reservation error: {error:?}"),
                            };
                            admitted.wait();
                            drop(permit);
                            released.wait();
                        }
                    });
                }
            }
        });
        for (worker, wins) in workers.iter().zip(&wins) {
            assert_eq!(wins.load(Ordering::Relaxed), ROUNDS);
            let permit = worker.try_reserve().unwrap();
            assert!(matches!(worker.try_reserve(), Err(KmsWorkerAdmissionError::QueueFull)));
            drop(permit);
        }
    }

    #[test]
    fn property_delta_disarm_prevents_late_pageflip_from_restoring_proof() {
        use oblivion_one::compositor::OutputPresentationMode;
        for enabled in [false, true] {
            let shared = Arc::new(WorkerShared::with_property_deltas(
                create_eventfd().unwrap(),
                enabled,
            ));
            let handle = KmsCommitWorkerHandle {
                shared: shared.clone(),
                join: Mutex::new(None),
            };
            let job = super::super::tests::test_job(998);
            let values = (OutputPresentationMode::Vsync, DrmContentType::Graphics);
            {
                let mut state = shared.state.lock().unwrap();
                state.inflight = Some(WorkerInFlight {
                    primary_geometry: job.primary_geometry,
                    bundle: job.identity(),
                    presentation_properties: enabled.then_some(values),
                    token: job.token,
                    transaction_id: job.transaction_id,
                    output_generation: job.output_epoch.get(),
                    kind: job.kind,
                    direct_content_key: None,
                    submit_returned_at_ns: monotonic_now_ns(),
                    pacing_ticket: None,
                });
                state.phase = KmsWorkerPhase::KernelInFlight;
                if enabled {
                    let cursor = oblivion_one::native::kms::AtomicCursorVisualState {
                        visible: true,
                        framebuffer_id: Some(99),
                        ..oblivion_one::native::kms::AtomicCursorVisualState::hidden(64, 64)
                    };
                    state.confirmed_cursor = Some(cursor);
                    state.pending_cursor = Some(cursor);
                    state.confirmed_presentation =
                        Some(super::super::queue::ConfirmedPresentationProperties {
                            primary_geometry: job.primary_geometry,
                            bundle: job.identity(),
                            values,
                        });
                }
            }
            handle.disable_property_deltas();
            handle.disable_property_deltas();
            handle
                .ack_pageflip_identity(job.identity(), job.transaction_id)
                .unwrap();
            let state = shared.state.lock().unwrap();
            assert!(!state.property_deltas_enabled);
            assert!(state.confirmed_presentation.is_none());
            assert!(state.confirmed_cursor.is_none());
            assert!(state.pending_cursor.is_none());
            assert_eq!(
                shared.metrics.snapshot().property_delta_invalidations,
                u64::from(enabled)
            );
        }
    }

    #[test]
    fn selected_geometry_probe_yields_to_new_presentation_reservation() {
        let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
        let concrete = Arc::new(ProbeExecutor {
            probes: AtomicUsize::new(0),
            submits: AtomicUsize::new(0),
            reject_probe: false,
        });
        let executor: Arc<dyn KmsCommitExecutor> = concrete.clone();
        {
            let mut state = shared.state.lock().unwrap();
            state.primary_geometry_probe_executing = true;
            state.phase = KmsWorkerPhase::TestOnly;
        }
        let reservation = shared.try_reserve().unwrap();
        let (response, result) = mpsc::sync_channel(1);
        run_primary_geometry_probe(
            &shared,
            &executor,
            KmsPrimaryGeometryProbe {
                framebuffer: FramebufferId::new(9).unwrap(),
                geometry: AtomicPlaneGeometry::fullscreen(640, 360).unwrap(),
                content_type: DrmContentType::Graphics,
                response,
            },
        );
        assert_eq!(
            result.recv().unwrap().unwrap_err().kind,
            AtomicKmsErrorKind::Busy
        );
        assert_eq!(concrete.probes.load(Ordering::Relaxed), 0);
        assert_eq!(concrete.submits.load(Ordering::Relaxed), 0);
        {
            let state = shared.state.lock().unwrap();
            assert_eq!(state.reserved_count(), 1);
            assert!(!state.primary_geometry_probe_executing);
            assert_eq!(state.phase, KmsWorkerPhase::Idle);
        }
        drop(reservation);
    }

    #[test]
    fn probe_runs_only_when_worker_is_idle_and_never_submits_a_real_commit() {
        let executor = Arc::new(ProbeExecutor {
            probes: AtomicUsize::new(0),
            submits: AtomicUsize::new(0),
            reject_probe: false,
        });
        let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
        let reservation = handle.try_reserve_admission_slot().unwrap();
        assert!(request(&handle).is_none());
        drop(reservation);

        assert_eq!(request(&handle), Some(Ok(())));
        assert_eq!(executor.probes.load(Ordering::Relaxed), 1);
        assert_eq!(executor.submits.load(Ordering::Relaxed), 0);
        assert_eq!(handle.direct_content_keys(), (None, None, None));
        assert!(handle.drain_events().is_empty());
    }

    #[test]
    fn test_only_rejection_is_returned_without_a_submit() {
        let executor = Arc::new(ProbeExecutor {
            probes: AtomicUsize::new(0),
            submits: AtomicUsize::new(0),
            reject_probe: true,
        });
        let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();

        let result = request(&handle).expect("idle probe is admitted");
        assert_eq!(
            result.unwrap_err().kind,
            AtomicKmsErrorKind::TestOnlyRejected
        );
        assert_eq!(executor.probes.load(Ordering::Relaxed), 1);
        assert_eq!(executor.submits.load(Ordering::Relaxed), 0);
        assert_eq!(handle.direct_content_keys(), (None, None, None));
        assert!(handle.drain_events().is_empty());
    }
}


#[cfg(test)]
#[test]
fn adaptive_held_commit_respects_slack_and_preserves_cursor_and_direct_policy() {
    use crate::native_output::presentation::kms_timing::KmsSubmitWindow;
    let timing = KmsPresentationTiming::Fixed(KmsSubmitWindow::try_new(10_000_000, 8_000_000, 200_000, 500_000).unwrap());
    assert_eq!(adaptive_held_wake(timing, KmsServiceClass::Primary, true, 200_000), 8_250_000);
    assert_eq!(adaptive_held_wake(timing, KmsServiceClass::Primary, false, 200_000), 8_000_000);
    assert_eq!(adaptive_held_wake(timing, KmsServiceClass::Primary, true, 900_000), 8_000_000);
    assert_eq!(adaptive_held_wake(timing, KmsServiceClass::DirectScanout, true, 200_000), 8_000_000);
    assert_eq!(adaptive_held_wake(timing, KmsServiceClass::CursorPlaneDelta, false, 200_000), timing.worker_wake_at_ns());
}


#[cfg(test)]
#[test]
fn fence_wait_is_interruptible_and_does_not_consume_fence() {
    let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
    let fence = create_eventfd().unwrap();
    let deadline = monotonic_now_ns().saturating_add(1_000_000_000);
    notify_eventfd(&fence).unwrap();
    assert!(wait_for_fence_or_deadline(&shared, &fence, deadline).unwrap() < deadline);
    // A second observation proves readiness wasn't consumed.
    assert!(wait_for_fence_or_deadline(&shared, &fence, deadline).unwrap() < deadline);
    assert_eq!(shared.metrics.snapshot().fence_hold_ready, 2);
    let pending = create_eventfd().unwrap();
    shared.request_quiesce();
    assert!(wait_for_fence_or_deadline(&shared, &pending, deadline).is_none());
}

#[cfg(test)]
#[test]
fn predicted_slow_fence_only_shortens_optional_fixed_primary_hold() {
    use crate::native_output::presentation::kms_timing::KmsSubmitWindow;
    let mut job = super::tests::test_job(820);
    job.kind = AtomicCommitKind::CompositedPrimary {
        transaction_id: job.transaction_id, frame_id: 820, framebuffer_id: 42,
    };
    job.presentation_timing = KmsPresentationTiming::Fixed(KmsSubmitWindow::try_new(10_000_000, 8_000_000, 200_000, 500_000).unwrap());
    if let KmsPrimaryUpdate::Framebuffer { in_fence, .. } = &mut job.primary {
        *in_fence = Some(create_eventfd().unwrap());
    }
    let wake = 8_250_000;
    let adjust = |job: &KmsCommitJob, policy, class| fence_adjusted_held_wake(job, class, policy, wake);
    assert_eq!(adjust(&job, HeldCommitPolicy::Adaptive, KmsServiceClass::Primary), wake);
    job.fence_completion_prediction_ns = Some(wake - 1);
    assert_eq!(adjust(&job, HeldCommitPolicy::Adaptive, KmsServiceClass::Primary), wake);
    job.fence_completion_prediction_ns = Some(wake);
    assert_eq!(adjust(&job, HeldCommitPolicy::Adaptive, KmsServiceClass::Primary), 8_000_000);
    assert_eq!(adjust(&job, HeldCommitPolicy::LateLatch, KmsServiceClass::Primary), wake);
    assert_eq!(adjust(&job, HeldCommitPolicy::Immediate, KmsServiceClass::Primary), wake);
    assert_eq!(adjust(&job, HeldCommitPolicy::Adaptive, KmsServiceClass::DirectScanout), wake);
    if let KmsPrimaryUpdate::Framebuffer { in_fence, .. } = &mut job.primary { *in_fence = None; }
    assert_eq!(adjust(&job, HeldCommitPolicy::Adaptive, KmsServiceClass::Primary), wake);
}

#[cfg(test)]
#[test]
fn pending_fence_does_not_extend_optional_hold() {
    let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
    let fence = create_eventfd().unwrap();
    let deadline = monotonic_now_ns().saturating_add(100_000);
    assert!(wait_for_fence_or_deadline(&shared, &fence, deadline).unwrap() >= deadline);
}

#[cfg(test)]
#[test]
fn failed_fence_readiness_does_not_release_optional_hold_early() {
    use std::os::fd::FromRawFd;
    let shared = Arc::new(WorkerShared::new(create_eventfd().unwrap()));
    let mut pipe = [-1; 2];
    assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    let fence = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
    let writer = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
    drop(writer);
    let deadline = monotonic_now_ns().saturating_add(5_000_000);
    assert!(wait_for_fence_or_deadline(&shared, &fence, deadline).unwrap() >= deadline);
    assert_eq!(shared.metrics.snapshot().fence_hold_unqualified, 1);
    assert_eq!(shared.metrics.snapshot().fence_hold_ready, 0);
}

#[cfg(test)]
#[test]
fn speculative_retry_wakes_at_expiry_without_extending_lease() {
    assert_eq!(retry_wake_at(100, 400, None), 500);
    assert_eq!(retry_wake_at(100, 400, Some(200)), 201);
    assert_eq!(retry_wake_at(100, 400, Some(50)), 100);
    assert_eq!(retry_wake_at(100, 400, Some(900)), 500);
    assert_eq!(retry_wake_at(u64::MAX - 1, 400, Some(u64::MAX)), u64::MAX);
}
