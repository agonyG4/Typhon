use super::thread::{
    KmsCommitExecutor, KmsWorkerFatalReason, KmsWorkerSubmission, KmsWorkerSubmitFailure,
};
use super::*;
use crate::native_output::output::test_cursor_for_worker;
use crate::native_output::runtime::NativeCursorOutputArbitration;
use crate::native_output::{OutputTransactionId, runtime::AtomicCommitKind};
use oblivion_one::native::kms::AtomicCursorVisualState;
use oblivion_one::native::kms::KmsBackendKind;
use oblivion_one::native::presentation_deadline::{
    MonotonicTimestampNs, PresentationTarget, PresentationTargetReason,
};
use std::{
    collections::VecDeque,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{Arc, Barrier, Mutex},
    time::{Duration, Instant},
};

#[test]
fn kms_job_reservation_validation_keeps_fixed_variable_and_o1_distinct() {
    use crate::native_output::presentation::kms_timing::KmsPresentationTiming;
    use crate::native_output::presentation::transaction::{
        FramePresentationReservation, VariablePresentationReservation,
    };
    use oblivion_one::native::buffering::PresentationOpportunity;
    use oblivion_one::native::presentation_timing::PresentationTiming;

    let mut job = test_job(77_001);
    let FramePresentationReservation::Fixed(target) = job.reservation else {
        panic!("test job starts fixed");
    };
    let fixed = FramePresentationReservation::Fixed(target);
    assert_eq!(job.validate_reservation_owner(fixed), Ok(()));

    let same_id_vrr = PresentationOpportunity::new(
        target.physical_opportunity().id(),
        PresentationTiming::VrrWindow {
            anchor: MonotonicTimestampNs::new(10),
            earliest_present: MonotonicTimestampNs::new(20),
            presentation_not_before: Some(MonotonicTimestampNs::new(40)),
            preferred_present: MonotonicTimestampNs::new(40),
            service_deadline: None,
            shortest_interval: Duration::from_millis(6),
            longest_interval: Some(Duration::from_millis(20)),
        },
    );
    assert_eq!(same_id_vrr.id(), target.physical_opportunity().id());
    let variable = FramePresentationReservation::Variable(
        VariablePresentationReservation::try_new(
            same_id_vrr,
            PresentationTargetReason::CommitTiming,
        )
        .expect("VRR opportunity creates variable reservation"),
    );
    assert_ne!(fixed, variable);

    job.reservation = variable;
    job.presentation_timing = KmsPresentationTiming::variable(20);
    assert_eq!(job.validate_presentation_timing_domain(), Ok(()));
    assert_eq!(job.validate_reservation_owner(variable), Ok(()));
    assert_eq!(
        job.validate_reservation_owner(fixed),
        Err(KmsCommitPayloadError::OwnerTargetMismatch)
    );

    job.reservation =
        crate::native_output::presentation::transaction::test_deferred_o1_reservation();
    assert_eq!(
        job.validate_presentation_timing_domain(),
        Err(KmsCommitPayloadError::DeferredO1Reservation)
    );
}

#[test]
fn worker_preferred_present_telemetry_reads_the_attached_reservation() {
    use crate::native_output::presentation::kms_timing::KmsPresentationTiming;
    use crate::native_output::presentation::transaction::FramePresentationReservation;
    use crate::native_output::presentation::transaction::VariablePresentationReservation;
    use oblivion_one::native::buffering::PresentationOpportunity;
    use oblivion_one::native::buffering::PresentationOpportunityId;
    use oblivion_one::native::presentation_timing::PresentationTiming;

    let make_job = |preferred_present_ns| {
        let mut job = test_job(77_002);
        let opportunity = PresentationOpportunity::new(
            PresentationOpportunityId::new(1, 77_002),
            PresentationTiming::VrrWindow {
                anchor: MonotonicTimestampNs::new(10),
                earliest_present: MonotonicTimestampNs::new(30),
                presentation_not_before: None,
                preferred_present: MonotonicTimestampNs::new(preferred_present_ns),
                service_deadline: None,
                shortest_interval: Duration::from_millis(6),
                longest_interval: Some(Duration::from_millis(20)),
            },
        );
        job.reservation = FramePresentationReservation::Variable(
            VariablePresentationReservation::try_new(
                opportunity,
                PresentationTargetReason::CommitTiming,
            )
            .expect("VRR opportunity creates variable reservation"),
        );
        job.presentation_timing = KmsPresentationTiming::variable(20);
        job
    };

    let first = make_job(40);
    let second = make_job(90);
    assert_eq!(first.validate_presentation_timing_domain(), Ok(()));
    assert_eq!(second.validate_presentation_timing_domain(), Ok(()));
    assert_eq!(first.variable_preferred_present_ns(), Some(40));
    assert_eq!(second.variable_preferred_present_ns(), Some(90));

    let mut fixed = test_job(77_003);
    assert_eq!(fixed.variable_preferred_present_ns(), None);
    fixed.reservation =
        crate::native_output::presentation::transaction::test_deferred_o1_reservation();
    assert_eq!(fixed.variable_preferred_present_ns(), None);
}

#[test]
fn worker_policy_defaults_to_auto() {
    assert_eq!(
        KmsCommitWorkerPolicy::default(),
        KmsCommitWorkerPolicy::Auto
    );
    assert_eq!(
        KmsCommitWorkerPolicy::from_env_value(None),
        KmsCommitWorkerPolicy::Auto
    );
}

#[test]
fn worker_policy_accepts_all_rollout_values() {
    assert_eq!(
        KmsCommitWorkerPolicy::parse(Some("off")).unwrap(),
        KmsCommitWorkerPolicy::Off
    );
    assert_eq!(
        KmsCommitWorkerPolicy::parse(Some("auto")).unwrap(),
        KmsCommitWorkerPolicy::Auto
    );
    assert_eq!(
        KmsCommitWorkerPolicy::parse(Some("force")).unwrap(),
        KmsCommitWorkerPolicy::Force
    );
}

#[test]
fn auto_atomic_uses_worker_when_startup_succeeds() {
    assert_eq!(
        KmsCommitWorkerPolicy::Auto
            .effective(KmsBackendKind::Atomic, true)
            .unwrap(),
        KmsCommitWorkerTransport::Worker
    );
}

#[test]
fn auto_atomic_falls_back_to_sync_when_startup_fails() {
    assert_eq!(
        KmsCommitWorkerPolicy::Auto
            .effective(KmsBackendKind::Atomic, false)
            .unwrap(),
        KmsCommitWorkerTransport::Synchronous
    );
}

#[test]
fn off_atomic_uses_sync_transport_without_a_worker() {
    assert_eq!(
        KmsCommitWorkerPolicy::Off
            .effective(KmsBackendKind::Atomic, false)
            .unwrap(),
        KmsCommitWorkerTransport::Synchronous
    );
}

#[test]
fn force_legacy_is_unsupported() {
    assert_eq!(
        KmsCommitWorkerPolicy::Force.effective(KmsBackendKind::Legacy, true),
        Err(KmsCommitWorkerStartupError::UnsupportedBackend)
    );
}

pub(super) fn test_job(token: u64) -> KmsCommitJob {
    let transaction_id = OutputTransactionId::new(
        std::num::NonZeroU64::new(token).expect("test transaction ID is nonzero"),
    );
    KmsCommitJob {
        primary_coverage: Default::default(),
        primary_geometry: None,
        bundle_id:
            crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(
                oblivion_one::native::kms::PageFlipToken::new(token).unwrap(),
            ),
        owners: KmsBundleOwners::legacy_unchecked(),
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        transaction_id,
        token: oblivion_one::native::kms::PageFlipToken::new(token).unwrap(),
        output_epoch: oblivion_one::native::OutputEpochId::initial(),
        crtc_id: 7,
        kind: AtomicCommitKind::DirectPrimary {
            transaction_id,
            direct_token: oblivion_one::native::kms::PageFlipToken::new(token).unwrap(),
            framebuffer_id: 42,
        },
        reservation:
            crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(
                PresentationTarget {
                    sequence: token,
                    presentation_time: MonotonicTimestampNs::new(0),
                    submit_not_before: MonotonicTimestampNs::new(0),
                    render_start_deadline: MonotonicTimestampNs::new(0),
                    refresh_interval: Duration::from_millis(16),
                    reason: PresentationTargetReason::ReactiveDouble,
                    clock_generation: 1,
                    estimated: true,
                    predicted_unreachable: false,
                    physical_claim:
                        oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                            sequence: token,
                            presentation_time: MonotonicTimestampNs::new(0),
                            clock_generation: 1,
                        },
                    selection_evidence: Default::default(),
                },
            ),
        presentation_timing:
            crate::native_output::presentation::kms_timing::KmsPresentationTiming::Fixed(
                crate::native_output::presentation::kms_timing::KmsSubmitWindow::try_new(
                    0, 0, 0, 0,
                )
                .unwrap(),
            ),
        validation_base: KmsValidationBase::Presented {
            output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
            snapshot: crate::native_output::presentation::plane::PresentedPlaneSnapshot::legacy(
                None,
            ),
            output_generation: 1,
            crtc_id: 7,
        },
        queued_at: MonotonicTimestampNs::new(0),
        primary: KmsPrimaryUpdate::Framebuffer {
            framebuffer: oblivion_one::native::kms::FramebufferId::new(42).unwrap(),
            in_fence: None,
            request_out_fence: false,
        },
        cursor: KmsCursorUpdate::Unchanged,
        cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden,
        primary_cursor_presentation: KmsPrimaryCursorPresentation::Preserve,
        cursor_pin: None,
        direct_primary_lease: None,
        overlay: Default::default(),
        fence_completion_prediction_ns: None,
        test_only_duration_ns: None,
        pacing_ticket: None,
        test_policy: KmsCommitTestPolicy::from_primary(KmsTestOnlyPolicy::Skip),
        ready_submit: false,
    }
}

#[test]
fn paced_job_rejects_ready_submit_ticket_mismatch() {
    let mut pacing = crate::native_output::pacing::NativeFramePacing::from_env();
    pacing.queue_visual(1, 1);
    let ticket = pacing
        .reserve_worker_submission(false)
        .unwrap()
        .expect("worker pacing ticket");

    let mut job = test_job(7_004);
    job.pacing_ticket = Some(ticket);
    job.ready_submit = true;

    assert_eq!(
        job.validate_pacing_ownership(),
        Err(KmsCommitPayloadError::PacingReadySubmitMismatch)
    );

    job.ready_submit = false;
    assert_eq!(job.validate_pacing_ownership(), Ok(()));
}

#[test]
fn direct_worker_payload_validation_after_ticket_attach_rejects_mismatch() {
    let mut pacing = crate::native_output::pacing::NativeFramePacing::from_env();
    pacing.queue_visual(1, 1);
    let ticket = pacing
        .reserve_worker_submission(false)
        .unwrap()
        .expect("worker pacing ticket");

    let mut job = test_job(7_005);
    job.pacing_ticket = Some(ticket);
    job.ready_submit = true;

    assert!(crate::native_output::validate_direct_worker_pacing(&job).is_err());
    assert!(pacing.cancel_worker_submission(Some(ticket)));
}

fn test_job_with_input_fence(token: u64, fence: OwnedFd) -> KmsCommitJob {
    let mut job = test_job(token);
    job.primary = KmsPrimaryUpdate::Framebuffer {
        framebuffer: oblivion_one::native::kms::FramebufferId::new(42).unwrap(),
        in_fence: Some(fence),
        request_out_fence: false,
    };
    job
}

fn test_cursor_job(token: u64) -> KmsCommitJob {
    let mut job = test_job(token);
    job.kind = AtomicCommitKind::PlaneDelta {
        transaction_id: job.transaction_id,
        cursor_epoch: token,
        framebuffer_id: Some(42),
    };
    job.primary = KmsPrimaryUpdate::Unchanged;
    job.cursor = KmsCursorUpdate::Disable;
    job.test_policy.cursor = KmsTestOnlyPolicy::Required;
    job
}

fn test_primary_job_with_cursor(
    token: u64,
    framebuffer_id: u32,
    cursor_pin: crate::native_output::output::CursorFramebufferPin,
) -> KmsCommitJob {
    let mut job = test_job(token);
    job.cursor = KmsCursorUpdate::Set(AtomicCursorVisualState {
        framebuffer_id: Some(framebuffer_id),
        visible: true,
        ..AtomicCursorVisualState::hidden(64, 64)
    });
    job.cursor_pin = Some(cursor_pin);
    job
}

fn test_composited_primary_job_with_cursor(
    token: u64,
    framebuffer_id: u32,
    cursor_pin: crate::native_output::output::CursorFramebufferPin,
) -> KmsCommitJob {
    let mut job = test_primary_job_with_cursor(token, framebuffer_id, cursor_pin);
    job.kind = AtomicCommitKind::CompositedPrimary {
        transaction_id: job.transaction_id,
        frame_id: token,
        framebuffer_id,
    };
    job
}

pub(super) fn test_input_fence() -> OwnedFd {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    assert!(fd >= 0, "test eventfd should be created");
    // SAFETY: eventfd returned a new owned descriptor for this test.
    unsafe { OwnedFd::from_raw_fd(fd) }
}

pub(super) fn fd_is_closed(raw_fd: i32) -> bool {
    unsafe { libc::fcntl(raw_fd, libc::F_GETFD) == -1 }
}

pub(super) fn fd_identity(raw_fd: i32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/self/fdinfo/{raw_fd}"))
        .ok()
        .and_then(|info| {
            info.lines().find_map(|line| {
                line.strip_prefix("eventfd-id:")
                    .map(str::trim)
                    .map(str::to_owned)
            })
        })
        .or_else(|| {
            std::fs::read_link(format!("/proc/self/fd/{raw_fd}"))
                .ok()
                .map(|target| target.to_string_lossy().into_owned())
        })
}

pub(super) fn fd_is_closed_or_reused(raw_fd: i32, original_identity: Option<&str>) -> bool {
    original_identity.is_some_and(|identity| fd_identity(raw_fd).as_deref() != Some(identity))
        || (original_identity.is_none() && fd_is_closed(raw_fd))
}

#[derive(Debug)]
struct FenceRecordingExecutor {
    outcomes: Mutex<VecDeque<Result<(), oblivion_one::native::kms::AtomicKmsErrorKind>>>,
    attempts: Mutex<Vec<i32>>,
}

impl KmsCommitExecutor for FenceRecordingExecutor {
    fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        let raw_fd = match &job.primary {
            KmsPrimaryUpdate::Framebuffer { in_fence, .. } => {
                in_fence.as_ref().map(AsRawFd::as_raw_fd)
            }
            KmsPrimaryUpdate::Unchanged => None,
        };
        self.attempts.lock().unwrap().push(raw_fd.unwrap_or(-1));
        let result = self.outcomes.lock().unwrap().pop_front().unwrap_or(Ok(()));
        match result {
            Ok(()) => Ok(KmsWorkerSubmission {
                out_fence: None,
                omitted_properties: 0,
            }),
            Err(kind) => Err(KmsWorkerSubmitFailure::new(kind, "fake Atomic ioctl")),
        }
    }
}

pub(super) fn wait_for_fence_event(
    handle: &KmsCommitWorkerHandle,
    token: u64,
    predicate: impl Fn(&KmsWorkerEvent) -> bool,
) -> Vec<KmsWorkerEvent> {
    let mut events = Vec::new();
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(1));
        events.extend(collect_events(handle));
        if events.iter().any(&predicate) {
            assert!(events.iter().any(|event| match event {
                KmsWorkerEvent::Submitted { ownership } => ownership.job.token.get() == token,
                KmsWorkerEvent::BusyDeferred {
                    token: event_token, ..
                }
                | KmsWorkerEvent::PageflipTimeout {
                    token: event_token, ..
                } => event_token.get() == token,
                KmsWorkerEvent::TestRejected { job, .. }
                | KmsWorkerEvent::SubmitRejected { job, .. }
                | KmsWorkerEvent::BusyExhausted { job, .. } => job.token.get() == token,
                KmsWorkerEvent::Quiesced { .. }
                | KmsWorkerEvent::CursorSidecarReturned { .. }
                | KmsWorkerEvent::ValidationBaseInvalidated { .. }
                | KmsWorkerEvent::Fatal { .. } => true,
            }));
            return events;
        }
    }
    panic!("worker did not produce the expected event for token {token}");
}

#[test]
fn busy_retry_preserves_input_fence_for_every_attempt() {
    let executor = Arc::new(FenceRecordingExecutor {
        outcomes: Mutex::new(VecDeque::from([
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
            Ok(()),
        ])),
        attempts: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let fence = test_input_fence();
    let raw_fd = fence.as_raw_fd();
    reserve_for_test(&handle, test_job(30).kind)
        .enqueue(test_job_with_input_fence(30, fence))
        .unwrap();

    let events = wait_for_fence_event(
        &handle,
        30,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 30),
    );
    assert_eq!(*executor.attempts.lock().unwrap(), vec![raw_fd, raw_fd]);
    handle
        .ack_pageflip(test_job(30).token, test_job(30).transaction_id, 1)
        .unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn successful_retry_releases_input_fence_after_submit() {
    let executor = Arc::new(FenceRecordingExecutor {
        outcomes: Mutex::new(VecDeque::from([
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
            Ok(()),
        ])),
        attempts: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let fence = test_input_fence();
    let raw_fd = fence.as_raw_fd();
    reserve_for_test(&handle, test_job(31).kind)
        .enqueue(test_job_with_input_fence(31, fence))
        .unwrap();
    let events = wait_for_fence_event(
        &handle,
        31,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 31),
    );
    assert_eq!(*executor.attempts.lock().unwrap(), vec![raw_fd, raw_fd]);
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if matches!(
                &ownership.job.primary,
                KmsPrimaryUpdate::Framebuffer { in_fence: None, .. }
            )
    )));
    handle
        .ack_pageflip(test_job(31).token, test_job(31).transaction_id, 1)
        .unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn busy_exhaustion_releases_input_fence_once() {
    let executor = Arc::new(FenceRecordingExecutor {
        outcomes: Mutex::new(VecDeque::from([
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
        ])),
        attempts: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let fence = test_input_fence();
    let raw_fd = fence.as_raw_fd();
    reserve_for_test(&handle, test_job(32).kind)
        .enqueue(test_job_with_input_fence(32, fence))
        .unwrap();
    let events = wait_for_fence_event(
        &handle,
        32,
        |event| matches!(event, KmsWorkerEvent::BusyExhausted { job, .. } if job.token.get() == 32),
    );
    assert_eq!(
        *executor.attempts.lock().unwrap(),
        vec![raw_fd, raw_fd, raw_fd]
    );
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn submit_rejection_releases_input_fence_once() {
    let executor = Arc::new(FenceRecordingExecutor {
        outcomes: Mutex::new(VecDeque::from([Err(
            oblivion_one::native::kms::AtomicKmsErrorKind::FlipRejected,
        )])),
        attempts: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let fence = test_input_fence();
    let raw_fd = fence.as_raw_fd();
    reserve_for_test(&handle, test_job(33).kind)
        .enqueue(test_job_with_input_fence(33, fence))
        .unwrap();
    let events = wait_for_fence_event(
        &handle,
        33,
        |event| matches!(event, KmsWorkerEvent::SubmitRejected { job, .. } if job.token.get() == 33),
    );
    assert_eq!(*executor.attempts.lock().unwrap(), vec![raw_fd]);
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn permission_rejected_atomic_commit_returns_its_exact_unsubmitted_job() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Err(
            oblivion_one::native::kms::AtomicKmsErrorKind::PermissionOrSession,
        )])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let job = test_job(33);
    let expected_token = job.token;
    let expected_transaction = job.transaction_id;
    let expected_kind = job.kind;
    let expected_framebuffer = match job.primary {
        KmsPrimaryUpdate::Framebuffer { framebuffer, .. } => framebuffer,
        KmsPrimaryUpdate::Unchanged => panic!("test job has a primary framebuffer"),
    };
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();

    let events = wait_for_fence_event(
        &handle,
        33,
        |event| matches!(event, KmsWorkerEvent::SubmitRejected { job, .. } if job.token == expected_token),
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, KmsWorkerEvent::Submitted { .. }))
    );
    let rejection = events
        .iter()
        .find_map(|event| match event {
            KmsWorkerEvent::SubmitRejected { job, error } => Some((job, error)),
            _ => None,
        })
        .expect("permission failure returns a rejected job");
    assert_eq!(rejection.0.token, expected_token);
    assert_eq!(rejection.0.transaction_id, expected_transaction);
    assert_eq!(rejection.0.kind, expected_kind);
    assert!(matches!(
        &rejection.0.primary,
        KmsPrimaryUpdate::Framebuffer { framebuffer, .. } if *framebuffer == expected_framebuffer
    ));
    assert_eq!(
        rejection.1.kind,
        oblivion_one::native::kms::AtomicKmsErrorKind::PermissionOrSession
    );
    assert!(
        !handle.inflight(),
        "a rejected ioctl is never acked as submitted"
    );

    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[derive(Debug)]
pub(super) struct BarrierExecutor {
    started: Barrier,
    release: Barrier,
    submitted: Mutex<Vec<u64>>,
}

impl KmsCommitExecutor for BarrierExecutor {
    fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        self.started.wait();
        self.release.wait();
        self.submitted.lock().unwrap().push(job.token.get());
        Ok(KmsWorkerSubmission {
            out_fence: None,
            omitted_properties: 0,
        })
    }
}

#[derive(Debug)]
pub(super) struct ScriptedExecutor {
    pub(super) outcomes: Mutex<VecDeque<Result<(), oblivion_one::native::kms::AtomicKmsErrorKind>>>,
    pub(super) submitted: Mutex<Vec<u64>>,
}

impl KmsCommitExecutor for ScriptedExecutor {
    fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        self.submitted.lock().unwrap().push(job.token.get());
        let result = self.outcomes.lock().unwrap().pop_front().unwrap_or(Ok(()));
        match result {
            Ok(()) => Ok(KmsWorkerSubmission {
                out_fence: None,
                omitted_properties: 0,
            }),
            Err(kind) => Err(KmsWorkerSubmitFailure::new(kind, "fake Atomic ioctl")),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum FatalAfterSuccessOutcome {
    Success,
    Panic,
}

#[derive(Debug)]
struct FatalAfterSuccessExecutor {
    outcomes: Mutex<VecDeque<FatalAfterSuccessOutcome>>,
}

impl KmsCommitExecutor for FatalAfterSuccessExecutor {
    fn submit(&self, _job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        match self
            .outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(FatalAfterSuccessOutcome::Success)
        {
            FatalAfterSuccessOutcome::Success => Ok(KmsWorkerSubmission {
                out_fence: None,
                omitted_properties: 0,
            }),
            FatalAfterSuccessOutcome::Panic => panic!("fake fatal worker submit"),
        }
    }
}

pub(super) fn wait_for_inflight(handle: &KmsCommitWorkerHandle) {
    for _ in 0..10_000 {
        if handle.inflight() {
            return;
        }
        std::thread::yield_now();
    }
    panic!("worker did not reach kernel-in-flight state");
}

fn assert_join_completes_without_draining(handle: Arc<KmsCommitWorkerHandle>) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let joiner = std::thread::spawn(move || sender.send(handle.join()).unwrap());
    let result = receiver
        .recv_timeout(Duration::from_secs(1))
        .expect("worker join should not wait for result consumption");
    assert!(result.is_ok());
    joiner.join().unwrap();
}

fn test_pending_sidecar(job: &KmsCommitJob, id: u64) -> CursorSidecar {
    let target = job.fixed_target().expect("test job has fixed timing");
    let transaction_id = OutputTransactionId::new(
        std::num::NonZeroU64::new(id.saturating_mul(100)).expect("sidecar transaction is nonzero"),
    );
    let transaction = Arc::new(
        crate::native_output::OutputTransaction::cursor_plane_delta(
            job.output_id,
            transaction_id,
            job.output_epoch.get(),
            MonotonicTimestampNs::new(id),
            target,
            oblivion_one::native::scheduler::NativeOutputPacingMode::ReactiveDouble,
            id,
            None,
            crate::native_output::OutputReleasePlan::Pageflip,
        )
        .unwrap(),
    );
    CursorSidecar {
        id: crate::native_output::presentation::plane::CursorSidecarId::new(
            std::num::NonZeroU64::new(id).expect("sidecar ID is nonzero"),
        ),
        transaction,
        revision: crate::native_output::presentation::plane::CursorRevision::initial(),
        assignment: crate::native_output::CursorPlaneAssignment::Atomic {
            desired_epoch: id,
            state: None,
        },
        lease: None,
        coupling: CursorSidecarCoupling::Independent,
        created_at: MonotonicTimestampNs::new(id),
        deadline: target,
        crtc_id: job.crtc_id,
        test_policy: KmsTestOnlyPolicy::Skip,
        cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden,
        capability_key: None,
        trace_reveal: None,
        validation_base: job.validation_base,
    }
}

#[test]
fn enqueue_rejects_deferred_o1_without_producer_validation() {
    let mut job = test_job(78_001);
    job.reservation =
        crate::native_output::presentation::transaction::test_deferred_o1_reservation();
    let valid_job = test_job(78_002);

    assert_invalid_enqueue_releases_capacity(
        job,
        KmsCommitPayloadError::DeferredO1Reservation,
        valid_job,
    );
}

#[test]
fn enqueue_rejects_variable_reservation_with_fixed_timing() {
    use crate::native_output::presentation::transaction::{
        FramePresentationReservation, VariablePresentationReservation,
    };
    use oblivion_one::native::buffering::{PresentationOpportunity, PresentationOpportunityId};
    use oblivion_one::native::presentation_timing::PresentationTiming;

    let mut job = test_job(78_003);
    let opportunity = PresentationOpportunity::new(
        PresentationOpportunityId::new(1, 78_003),
        PresentationTiming::VrrWindow {
            anchor: MonotonicTimestampNs::new(10),
            earliest_present: MonotonicTimestampNs::new(20),
            presentation_not_before: None,
            preferred_present: MonotonicTimestampNs::new(30),
            service_deadline: None,
            shortest_interval: Duration::from_millis(6),
            longest_interval: Some(Duration::from_millis(20)),
        },
    );
    job.reservation = FramePresentationReservation::Variable(
        VariablePresentationReservation::try_new(
            opportunity,
            PresentationTargetReason::CommitTiming,
        )
        .expect("VRR opportunity creates variable reservation"),
    );

    assert_invalid_enqueue_releases_capacity(
        job,
        KmsCommitPayloadError::PresentationTimingMismatch,
        test_job(78_004),
    );
}

#[test]
fn enqueue_rejects_fixed_reservation_with_variable_timing() {
    let mut job = test_job(78_006);
    job.presentation_timing =
        crate::native_output::presentation::kms_timing::KmsPresentationTiming::variable(20);

    assert_invalid_enqueue_releases_capacity(
        job,
        KmsCommitPayloadError::PresentationTimingMismatch,
        test_job(78_007),
    );
}

#[test]
fn enqueue_preserves_valid_fixed_job_unchanged() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::new()),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let job = test_job(78_005);
    let token = job.token;
    let transaction_id = job.transaction_id;
    let reservation = job.reservation;
    let presentation_timing = job.presentation_timing;

    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(
        &handle,
        token.get(),
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token == token),
    );
    let submitted = events
        .iter()
        .find_map(|event| match event {
            KmsWorkerEvent::Submitted { ownership } => Some(&ownership.job),
            _ => None,
        })
        .expect("worker submitted the fixed job");
    assert_eq!(submitted.reservation, reservation);
    assert_eq!(submitted.presentation_timing, presentation_timing);
    assert_eq!(
        executor.submitted.lock().unwrap().as_slice(),
        &[token.get()]
    );

    handle.ack_pageflip(token, transaction_id, 1).unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

pub(super) fn assert_invalid_enqueue_releases_capacity(
    invalid_job: KmsCommitJob,
    expected: KmsCommitPayloadError,
    valid_job: KmsCommitJob,
) {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::new()),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let invalid_token = invalid_job.token;
    let invalid_identity = invalid_job.identity();
    let invalid_reservation = invalid_job.reservation;
    let invalid_timing = invalid_job.presentation_timing;
    let jobs_enqueued_before = handle.metrics_snapshot().jobs_enqueued;

    let error = reserve_for_test(&handle, invalid_job.kind)
        .enqueue(invalid_job)
        .expect_err("malformed executable payloads must fail synchronously");

    assert_eq!(
        error.failure,
        super::KmsCommitEnqueueFailure::InvalidPayload(expected)
    );
    assert_eq!(error.job.token, invalid_token);
    assert_eq!(error.job.identity(), invalid_identity);
    assert_eq!(error.job.reservation, invalid_reservation);
    assert_eq!(error.job.presentation_timing, invalid_timing);
    assert_eq!(handle.queue_depth(), 0);
    assert_eq!(
        handle.metrics_snapshot().jobs_enqueued,
        jobs_enqueued_before
    );
    assert!(handle.admission_available());

    let valid_token = valid_job.token;
    let valid_transaction_id = valid_job.transaction_id;
    reserve_for_test(&handle, valid_job.kind)
        .enqueue(valid_job)
        .expect("the rejected permit released capacity for valid work");
    wait_for_inflight(&handle);
    assert_eq!(
        executor.submitted.lock().unwrap().as_slice(),
        &[valid_token.get()]
    );
    handle
        .ack_pageflip(valid_token, valid_transaction_id, 1)
        .unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

fn offer_pending_sidecar(handle: &KmsCommitWorkerHandle, mut sidecar: CursorSidecar) {
    for _ in 0..10_000 {
        match handle.offer_cursor_sidecar(sidecar) {
            Ok(replaced) => {
                assert!(replaced.is_none());
                return;
            }
            Err(error) if error.reason == KmsWorkerAdmissionError::AdmissionContention => {
                sidecar = *error.sidecar;
                std::thread::yield_now();
            }
            Err(error) => panic!("pending sidecar offer failed: {:?}", error.reason),
        }
    }
    panic!("pending sidecar offer remained contended");
}

fn collect_events(handle: &KmsCommitWorkerHandle) -> Vec<KmsWorkerEvent> {
    handle.drain_notified_events().unwrap()
}

fn assert_worker_quiescing(handle: &KmsCommitWorkerHandle, kind: AtomicCommitKind) {
    for _ in 0..100 {
        match handle.try_reserve_admission(kind) {
            Err(KmsWorkerAdmissionError::Quiescing | KmsWorkerAdmissionError::Stopped) => return,
            Err(KmsWorkerAdmissionError::AdmissionContention) => std::thread::yield_now(),
            Err(error) => panic!("unexpected admission result after pre-revoke: {error:?}"),
            Ok(_) => panic!("worker accepted admission after pre-revoke boundary"),
        }
    }
    panic!("worker did not enter quiescing state after pre-revoke boundary");
}

pub(super) fn reserve_for_test(
    handle: &KmsCommitWorkerHandle,
    kind: AtomicCommitKind,
) -> KmsCommitAdmissionPermit {
    loop {
        match handle.try_reserve_admission(kind) {
            Ok(permit) => return permit,
            Err(KmsWorkerAdmissionError::AdmissionContention) => std::thread::yield_now(),
            Err(error) => panic!("test admission failed unexpectedly: {error:?}"),
        }
    }
}

#[test]
fn runtime_queue_depth_metrics_match_real_runtime_state() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::new()),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();

    handle.record_runtime_queue_state(1, true);
    let metrics = handle.metrics_snapshot();
    assert_eq!(metrics.runtime_queue_depth, 1);
    assert_eq!(metrics.runtime_queue_depth_max, 1);
    assert_eq!(metrics.runtime_kernel_inflight, 1);

    handle.record_runtime_queue_state(0, false);
    let metrics = handle.metrics_snapshot();
    assert_eq!(metrics.runtime_queue_depth, 0);
    assert_eq!(metrics.runtime_queue_depth_max, 1);
    assert_eq!(metrics.runtime_kernel_inflight, 0);

    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn main_thread_admission_returns_immediately_when_full() {
    let executor = Arc::new(BarrierExecutor {
        started: Barrier::new(2),
        release: Barrier::new(2),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    reserve_for_test(
        &handle,
        AtomicCommitKind::DirectPrimary {
            transaction_id: test_job(1).transaction_id,
            direct_token: test_job(1).token,
            framebuffer_id: 42,
        },
    )
    .enqueue(test_job(1))
    .unwrap();
    executor.started.wait();

    reserve_for_test(
        &handle,
        AtomicCommitKind::DirectPrimary {
            transaction_id: test_job(2).transaction_id,
            direct_token: test_job(2).token,
            framebuffer_id: 42,
        },
    )
    .enqueue(test_job(2))
    .unwrap();
    assert!(matches!(
        handle.try_reserve_admission(test_job(3).kind),
        Err(KmsWorkerAdmissionError::QueueFull)
    ));

    executor.release.wait();
    for _ in 0..100 {
        if handle.inflight() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    handle
        .ack_pageflip(test_job(1).token, test_job(1).transaction_id, 1)
        .unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn pre_revoke_authority_waits_for_active_submit_and_closes_admission() {
    let executor = Arc::new(BarrierExecutor {
        started: Barrier::new(2),
        release: Barrier::new(2),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    reserve_for_test(&handle, test_job(60).kind)
        .enqueue(test_job(60))
        .unwrap();
    executor.started.wait();

    let authority = handle.quiesce_authority();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            authority.request_quiesce();
            done_tx.send(()).unwrap();
        });
        assert!(done_rx.recv_timeout(Duration::from_millis(10)).is_err());

        executor.release.wait();
        done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("pre-revoke authority should complete after submit returns");
    });

    assert_worker_quiescing(&handle, test_job(61).kind);
    handle
        .ack_pageflip(test_job(60).token, test_job(60).transaction_id, 1)
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn no_worker_pre_disable_hook_is_a_noop() {
    let hook = crate::native_output::NativeSeatPreDisableHook::default();

    assert!(!hook.invoke());
}

#[test]
fn recovered_worker_replaces_pre_disable_hook_authority() {
    let hook = crate::native_output::NativeSeatPreDisableHook::default();
    let first = KmsCommitWorkerHandle::start(Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::new()),
        submitted: Mutex::new(Vec::new()),
    }))
    .unwrap();
    reserve_for_test(&first, test_job(62).kind)
        .enqueue(test_job(62))
        .unwrap();
    for _ in 0..100 {
        if first.inflight() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    hook.install(Some(first.quiesce_authority()));
    assert!(hook.invoke());
    assert_worker_quiescing(&first, test_job(62).kind);
    first
        .ack_pageflip(test_job(62).token, test_job(62).transaction_id, 1)
        .unwrap();
    first.join().unwrap();

    let second = KmsCommitWorkerHandle::start(Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::new()),
        submitted: Mutex::new(Vec::new()),
    }))
    .unwrap();
    reserve_for_test(&second, test_job(63).kind)
        .enqueue(test_job(63))
        .unwrap();
    for _ in 0..100 {
        if second.inflight() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    hook.install(Some(second.quiesce_authority()));
    assert!(hook.invoke());
    assert_worker_quiescing(&second, test_job(63).kind);
    second
        .ack_pageflip(test_job(63).token, test_job(63).transaction_id, 1)
        .unwrap();
    second.join().unwrap();
}

#[test]
fn idle_control_boundary_excludes_admission_and_refuses_reserved_or_quiesced_lane() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::new()),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let permit = reserve_for_test(&handle, test_job(20).kind);
    assert!(handle.with_idle_control_boundary(|| panic!("reserved lane")).is_none());
    drop(permit);
    let result = (0..1000).find_map(|_| {
        let result=handle.with_idle_control_boundary(|| {
            assert!(matches!(handle.try_reserve_admission(test_job(21).kind),
                Err(KmsWorkerAdmissionError::AdmissionContention)));
            42
        });
        if result.is_none(){std::thread::yield_now();}
        result
    });
    assert_eq!(result,Some(42));
    handle.request_quiesce();
    assert!(handle.with_idle_control_boundary(|| panic!("quiesced lane")).is_none());
    handle.join().unwrap();
}

#[test]
fn idle_worker_has_only_one_reserved_ready_slot() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::new()),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let permit = reserve_for_test(&handle, test_job(20).kind);
    assert!(matches!(
        handle.try_reserve_admission(test_job(21).kind),
        Err(KmsWorkerAdmissionError::QueueFull)
    ));
    drop(permit);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn fifo_order_is_preserved_and_second_submit_waits_for_ack() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(()), Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let first = test_job(1);
    let first_identity = first.identity();
    reserve_for_test(&handle, test_job(1).kind)
        .enqueue(first)
        .unwrap();
    for _ in 0..100 {
        if handle.submission_active() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut second = test_job(2);
    second.validation_base = KmsValidationBase::Predecessor(first_identity);
    reserve_for_test(&handle, second.kind)
        .enqueue(second)
        .unwrap();

    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(*executor.submitted.lock().unwrap(), vec![1]);
    handle
        .ack_pageflip(test_job(1).token, test_job(1).transaction_id, 1)
        .unwrap();
    for _ in 0..100 {
        if executor.submitted.lock().unwrap().len() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(*executor.submitted.lock().unwrap(), vec![1, 2]);
    handle
        .ack_pageflip(test_job(2).token, test_job(2).transaction_id, 1)
        .unwrap();
    handle.request_quiesce();
    let _ = collect_events(&handle);
    handle.join().unwrap();
}

#[test]
fn queued_successor_can_be_cancelled_before_predecessor_ack() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let first = test_job(8101);
    let first_identity = first.identity();
    let first_transaction = first.transaction_id;
    reserve_for_test(&handle, first.kind).enqueue(first).unwrap();
    wait_for_inflight(&handle);

    let mut successor = test_job(8102);
    successor.kind = AtomicCommitKind::CompositedPrimary {
        transaction_id: successor.transaction_id,
        frame_id: 9102,
        framebuffer_id: 42,
    };
    successor.validation_base = KmsValidationBase::Predecessor(first_identity);
    let token = successor.token;
    let transaction_id = successor.transaction_id;
    let reservation = successor.reservation;
    reserve_for_test(&handle, successor.kind).enqueue(successor).unwrap();
    let cancelled = handle.cancel_queued_primary(
        token, transaction_id, 1, 7, reservation, 9102,
    );
    assert!(matches!(cancelled, KmsWorkerQueuedCancellation::Cancelled(_)));
    assert!(handle.inflight());
    handle.ack_pageflip_identity(first_identity, first_transaction).unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
    assert_eq!(*executor.submitted.lock().unwrap(), vec![8101]);
}

#[test]
fn quiesce_rejects_new_admission() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::new()),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    handle.request_quiesce();
    assert!(matches!(
        handle.try_reserve_admission(test_job(1).kind),
        Err(KmsWorkerAdmissionError::Quiescing)
    ));
    handle.join().unwrap();
}

#[test]
fn busy_retry_budget_is_bounded_and_returns_one_terminal_event() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
        ])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    reserve_for_test(&handle, test_job(9).kind)
        .enqueue(test_job(9))
        .unwrap();

    let mut events = Vec::new();
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(1));
        events.extend(collect_events(&handle));
        if events
            .iter()
            .any(|event| matches!(event, KmsWorkerEvent::BusyExhausted { .. }))
        {
            break;
        }
    }
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::BusyDeferred { .. }))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::BusyExhausted { .. }))
            .count(),
        1
    );
    let retry_not_before = events
        .iter()
        .filter_map(|event| match event {
            KmsWorkerEvent::BusyDeferred {
                retry_not_before_ns,
                ..
            } => Some(*retry_not_before_ns),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(retry_not_before.len(), 2);
    assert!(retry_not_before[0] < retry_not_before[1]);
    assert_eq!(*executor.submitted.lock().unwrap(), vec![9, 9, 9]);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn one_eventfd_wakeup_drains_all_available_worker_results() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::FlipRejected),
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::FlipRejected),
        ])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    reserve_for_test(&handle, test_job(10).kind)
        .enqueue(test_job(10))
        .unwrap();
    let mut first_events = Vec::new();
    for _ in 0..100 {
        first_events.extend(collect_events(&handle));
        if first_events.iter().any(|event| {
                matches!(event, KmsWorkerEvent::SubmitRejected { job, .. } if job.token.get() == 10)
            }) {
                break;
            }
        std::thread::sleep(Duration::from_millis(1));
    }
    reserve_for_test(&handle, test_job(11).kind)
        .enqueue(test_job(11))
        .unwrap();
    let mut events = first_events;
    for _ in 0..100 {
        events.extend(collect_events(&handle));
        if events.iter().any(|event| {
                matches!(event, KmsWorkerEvent::SubmitRejected { job, .. } if job.token.get() == 11)
            }) {
                break;
            }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(events.iter().any(|event| {
        matches!(event, KmsWorkerEvent::SubmitRejected { job, .. } if job.token.get() == 11)
    }));
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn worker_emits_one_pageflip_timeout_for_inflight_commit() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    reserve_for_test(&handle, test_job(13).kind)
        .enqueue(test_job(13))
        .unwrap();
    let mut events = Vec::new();
    for _ in 0..1_200 {
        events.extend(collect_events(&handle));
        if events
            .iter()
            .any(|event| matches!(event, KmsWorkerEvent::PageflipTimeout { .. }))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::PageflipTimeout { .. }))
            .count(),
        1
    );
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn worker_pageflip_timeout_deadline_survives_repeated_wakeups() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    reserve_for_test(&handle, test_job(14).kind)
        .enqueue(test_job(14))
        .unwrap();

    let mut events = Vec::new();
    let submitted_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < submitted_deadline
        && !events
            .iter()
            .any(|event| matches!(event, KmsWorkerEvent::Submitted { .. }))
    {
        events.extend(collect_events(&handle));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        events
            .iter()
            .any(|event| matches!(event, KmsWorkerEvent::Submitted { .. }))
    );

    let timeout_deadline = Instant::now() + Duration::from_millis(1_300);
    while Instant::now() < timeout_deadline
        && !events
            .iter()
            .any(|event| matches!(event, KmsWorkerEvent::PageflipTimeout { .. }))
    {
        handle.notify_work_for_test();
        events.extend(collect_events(&handle));
        std::thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::PageflipTimeout { .. }))
            .count(),
        1
    );
    handle.request_quiesce();
    handle.join().unwrap();
}

struct PanicExecutor;

impl KmsCommitExecutor for PanicExecutor {
    fn submit(&self, _job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        panic!("fake worker panic");
    }
}

#[test]
fn worker_panic_becomes_fatal_event() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(PanicExecutor)).unwrap();
    reserve_for_test(&handle, test_job(12).kind)
        .enqueue(test_job(12))
        .unwrap();
    let mut events = Vec::new();
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(1));
        events.extend(collect_events(&handle));
        if events
            .iter()
            .any(|event| matches!(event, KmsWorkerEvent::Fatal { .. }))
        {
            break;
        }
    }
    assert!(events.iter().any(|event| {
        matches!(
            event,
            KmsWorkerEvent::Fatal {
                reason: KmsWorkerFatalReason::Panic,
                uncertain_submit: true,
            }
        )
    }));
    let fatal_jobs = handle.take_fatal_jobs();
    assert_eq!(fatal_jobs.len(), 1);
    assert!(fatal_jobs[0].uncertain_submit);
    assert!(handle.take_fatal_jobs().is_empty());
    drop(fatal_jobs);
    handle.join().unwrap();
}

#[test]
fn plane_delta_pageflip_ack_releases_worker_inflight() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let job = test_cursor_job(14);
    let token = job.token;
    let transaction_id = job.transaction_id;
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(
        &handle,
        14,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 14),
    );
    handle.ack_pageflip(token, transaction_id, 1).unwrap();
    assert!(!handle.inflight());
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn duplicate_worker_pageflip_ack_is_rejected() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let job = test_job(15);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(
        &handle,
        15,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 15),
    );
    handle
        .ack_pageflip(test_job(15).token, test_job(15).transaction_id, 1)
        .unwrap();
    assert_eq!(
        handle.ack_pageflip(test_job(15).token, test_job(15).transaction_id, 1),
        Err(super::thread::KmsWorkerAckError::NoInFlightCommit)
    );
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn wrong_worker_ack_preserves_inflight() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(()), Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let job = test_job(16);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(
        &handle,
        16,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 16),
    );
    assert_eq!(
        handle.ack_pageflip(test_job(17).token, test_job(16).transaction_id, 1),
        Err(super::thread::KmsWorkerAckError::TokenMismatch)
    );
    assert!(handle.inflight());
    handle
        .ack_pageflip(test_job(16).token, test_job(16).transaction_id, 1)
        .unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn eventfd_notification_failure_marks_worker_fatal() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Err(
            oblivion_one::native::kms::AtomicKmsErrorKind::FlipRejected,
        )])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let value = u64::MAX - 1;
    let written = unsafe {
        libc::write(
            handle.event_fd(),
            (&value as *const u64).cast(),
            std::mem::size_of::<u64>(),
        )
    };
    assert_eq!(written, std::mem::size_of::<u64>() as isize);
    reserve_for_test(&handle, test_job(17).kind)
        .enqueue(test_job(17))
        .unwrap();

    for _ in 0..200 {
        if handle.fatal_reason().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        handle.fatal_reason(),
        Some(KmsWorkerFatalReason::EventNotification)
    );
    assert!(matches!(
        handle.try_reserve_admission(test_job(18).kind),
        Err(KmsWorkerAdmissionError::Fatal)
    ));
    handle.join().unwrap();
    let events = handle.drain_events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                KmsWorkerEvent::SubmitRejected { job, .. } if job.token.get() == 17
            ))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                KmsWorkerEvent::Fatal {
                    reason: KmsWorkerFatalReason::EventNotification,
                    uncertain_submit: false,
                }
            ))
            .count(),
        1
    );
}

#[test]
fn notification_failure_does_not_drop_owned_queued_job() {
    let executor = Arc::new(FenceRecordingExecutor {
        outcomes: Mutex::new(VecDeque::from([Err(
            oblivion_one::native::kms::AtomicKmsErrorKind::Busy,
        )])),
        attempts: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let value = u64::MAX - 1;
    let written = unsafe {
        libc::write(
            handle.event_fd(),
            (&value as *const u64).cast(),
            std::mem::size_of::<u64>(),
        )
    };
    assert_eq!(written, std::mem::size_of::<u64>() as isize);
    let fence = test_input_fence();
    let raw_fd = fence.as_raw_fd();
    let original_identity = fd_identity(raw_fd);
    let job = test_job_with_input_fence(19, fence);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    for _ in 0..200 {
        if handle.fatal_reason().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        handle.fatal_reason(),
        Some(KmsWorkerFatalReason::EventNotification)
    );
    let fatal_jobs = handle.take_fatal_jobs();
    assert_eq!(fatal_jobs.len(), 1);
    assert_eq!(fd_identity(raw_fd).as_deref(), original_identity.as_deref());
    drop(fatal_jobs);
    assert!(fd_is_closed_or_reused(raw_fd, original_identity.as_deref()));
    handle.join().unwrap();
    let events = handle.drain_events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::BusyDeferred { token, .. } if token.get() == 19))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                KmsWorkerEvent::Fatal {
                    reason: KmsWorkerFatalReason::EventNotification,
                    uncertain_submit: false,
                }
            ))
            .count(),
        1
    );
}

#[test]
fn undrained_completion_results_do_not_block_quiesce_or_join() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(()); 9])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = Arc::new(KmsCommitWorkerHandle::start(executor).unwrap());

    let mut predecessor = None;
    for token in 1..=9 {
        let mut job = test_job(token);
        if let Some(identity) = predecessor {
            job.validation_base = KmsValidationBase::Predecessor(identity);
        }
        let identity = job.identity();
        let transaction_id = job.transaction_id;
        reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
        wait_for_inflight(&handle);
        handle
            .ack_pageflip(test_job(token).token, transaction_id, 1)
            .unwrap();
        predecessor = Some(identity);
    }

    handle.request_quiesce();
    assert_join_completes_without_draining(Arc::clone(&handle));

    let events = handle.drain_events();
    let submitted_tokens = events
        .iter()
        .filter_map(|event| match event {
            KmsWorkerEvent::Submitted { ownership } => Some(ownership.job.token.get()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(submitted_tokens, (1..=9).collect::<Vec<_>>());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::Submitted { .. }))
            .count(),
        9
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::Quiesced { .. }))
            .count(),
        1
    );
    assert!(handle.drain_events().is_empty());
}

#[test]
fn fatal_publication_does_not_wait_for_undrained_completion_results() {
    let outcomes = [FatalAfterSuccessOutcome::Success; 9]
        .into_iter()
        .chain([FatalAfterSuccessOutcome::Panic])
        .collect::<VecDeque<_>>();
    let executor = Arc::new(FatalAfterSuccessExecutor {
        outcomes: Mutex::new(outcomes),
    });
    let handle = Arc::new(KmsCommitWorkerHandle::start(executor).unwrap());

    let mut predecessor = None;
    for token in 1..=9 {
        let mut job = test_job(token);
        if let Some(identity) = predecessor {
            job.validation_base = KmsValidationBase::Predecessor(identity);
        }
        let identity = job.identity();
        let transaction_id = job.transaction_id;
        reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
        wait_for_inflight(&handle);
        handle
            .ack_pageflip(test_job(token).token, transaction_id, 1)
            .unwrap();
        predecessor = Some(identity);
    }

    let mut fatal_job = test_job(10);
    fatal_job.validation_base =
        KmsValidationBase::Predecessor(predecessor.expect(
            "the ninth successful submission establishes the predecessor for the fatal job",
        ));
    reserve_for_test(&handle, fatal_job.kind)
        .enqueue(fatal_job)
        .unwrap();
    for _ in 0..10_000 {
        if handle.fatal_reason().is_some() {
            break;
        }
        std::thread::yield_now();
    }
    assert_eq!(handle.fatal_reason(), Some(KmsWorkerFatalReason::Panic));

    let fatal_jobs = handle.take_fatal_jobs();
    assert_eq!(fatal_jobs.len(), 1);
    assert_eq!(fatal_jobs[0].job.token.get(), 10);
    assert!(fatal_jobs[0].uncertain_submit);

    assert_join_completes_without_draining(Arc::clone(&handle));
    let events = handle.drain_events();
    let submitted_tokens = events
        .iter()
        .filter_map(|event| match event {
            KmsWorkerEvent::Submitted { ownership } => Some(ownership.job.token.get()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(submitted_tokens, (1..=9).collect::<Vec<_>>());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::Submitted { .. }))
            .count(),
        9
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                KmsWorkerEvent::Fatal {
                    reason: KmsWorkerFatalReason::Panic,
                    uncertain_submit: true,
                }
            ))
            .count(),
        1
    );
    assert!(handle.drain_events().is_empty());
}

#[test]
fn eventfd_failure_preserves_submitted_ownership_and_uncertain_state() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let value = u64::MAX - 1;
    let written = unsafe {
        libc::write(
            handle.event_fd(),
            (&value as *const u64).cast(),
            std::mem::size_of::<u64>(),
        )
    };
    assert_eq!(written, std::mem::size_of::<u64>() as isize);

    let job = test_job(20);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while handle.fatal_reason().is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        handle.fatal_reason(),
        Some(KmsWorkerFatalReason::EventNotification)
    );
    assert!(handle.inflight());

    handle.join().unwrap();
    let events = handle.drain_events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 20
            ))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                KmsWorkerEvent::Fatal {
                    reason: KmsWorkerFatalReason::EventNotification,
                    uncertain_submit: true,
                }
            ))
            .count(),
        1
    );
    assert!(handle.take_fatal_jobs().is_empty());
}

#[test]
fn quiesce_returns_queued_job_and_sidecar_once_with_undrained_results() {
    let executor = Arc::new(BarrierExecutor {
        started: Barrier::new(2),
        release: Barrier::new(2),
        submitted: Mutex::new(Vec::new()),
    });
    let worker_executor: Arc<dyn KmsCommitExecutor> = executor.clone();
    let handle = KmsCommitWorkerHandle::start(worker_executor).unwrap();

    let first = test_job(21);
    let first_transaction_id = first.transaction_id;
    reserve_for_test(&handle, first.kind)
        .enqueue(first)
        .unwrap();
    executor.started.wait();

    let second = test_job(22);
    let second_token = second.token;
    let second_kind = second.kind;
    reserve_for_test(&handle, second_kind)
        .enqueue(second)
        .unwrap();
    let sidecar = test_pending_sidecar(&test_job(22), 2_200);
    let sidecar_id = sidecar.id;
    offer_pending_sidecar(&handle, sidecar);

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            handle.request_quiesce();
            sender.send(()).unwrap();
        });
        assert!(receiver.recv_timeout(Duration::from_millis(10)).is_err());
        executor.release.wait();
        receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("quiesce should complete after submit returns");
    });

    handle
        .ack_pageflip(test_job(21).token, first_transaction_id, 1)
        .unwrap();
    handle.join().unwrap();
    let events = handle.drain_events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 21))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                KmsWorkerEvent::Quiesced {
                    returned_jobs,
                    returned_sidecar: Some(sidecar),
                } if returned_jobs.iter().filter(|job| job.token == second_token).count() == 1
                    && sidecar.id == sidecar_id
            ))
            .count(),
        1
    );
    assert!(handle.take_pending_cursor_sidecar().is_none());
    assert!(handle.drain_events().is_empty());
}

#[test]
fn completion_drain_is_one_shot_and_does_not_duplicate_settlement() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let job = test_job(23);
    let transaction_id = job.transaction_id;
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    wait_for_inflight(&handle);
    handle
        .ack_pageflip(test_job(23).token, transaction_id, 1)
        .unwrap();
    handle.request_quiesce();
    handle.join().unwrap();

    let first_drain = handle.drain_events();
    assert_eq!(
        first_drain
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::Submitted { .. }))
            .count(),
        1
    );
    assert_eq!(
        first_drain
            .iter()
            .filter(|event| matches!(event, KmsWorkerEvent::Quiesced { .. }))
            .count(),
        1
    );
    assert!(handle.drain_events().is_empty());
}

#[test]
fn shutdown_ack_never_releases_queued_next_job() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(()), Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    reserve_for_test(&handle, test_job(40).kind)
        .enqueue(test_job(40))
        .unwrap();
    wait_for_fence_event(
        &handle,
        40,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 40),
    );
    reserve_for_test(&handle, test_job(41).kind)
        .enqueue(test_job(41))
        .unwrap();

    let snapshot = handle.begin_shutdown_quiesce().unwrap();
    assert_eq!(
        snapshot.queued_job.as_ref().map(|job| job.token.get()),
        Some(41)
    );
    assert_eq!(snapshot.inflight.map(|commit| commit.token.get()), Some(40));

    handle
        .ack_pageflip(test_job(40).token, test_job(40).transaction_id, 1)
        .unwrap();
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(*executor.submitted.lock().unwrap(), vec![40]);
    assert!(!handle.inflight());
    assert_eq!(handle.queue_depth(), 0);
    handle.join().unwrap();
}

#[test]
fn shutdown_admission_waits_for_ioctl_before_returning_inflight_identity() {
    let executor = Arc::new(BarrierExecutor {
        started: Barrier::new(2),
        release: Barrier::new(2),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    reserve_for_test(&handle, test_job(43).kind)
        .enqueue(test_job(43))
        .unwrap();
    executor.started.wait();

    std::thread::scope(|scope| {
        let shutdown = scope.spawn(|| handle.begin_shutdown_quiesce().unwrap());
        executor.release.wait();
        let snapshot = shutdown.join().unwrap();
        assert!(snapshot.queued_job.is_none());
        assert_eq!(snapshot.inflight.map(|commit| commit.token.get()), Some(43));
    });

    handle
        .ack_pageflip(test_job(43).token, test_job(43).transaction_id, 1)
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn shutdown_returned_job_is_detached_once() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::new()),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    reserve_for_test(&handle, test_job(42).kind)
        .enqueue(test_job(42))
        .unwrap();

    let snapshot = handle.begin_shutdown_quiesce().unwrap();
    assert_eq!(
        snapshot.queued_job.as_ref().map(|job| job.token.get()),
        Some(42)
    );
    let second = handle.begin_shutdown_quiesce().unwrap();
    assert!(second.queued_job.is_none());
    handle.join().unwrap();
}

#[test]
fn shutdown_quiesce_with_normal_ack_terminates_worker() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    reserve_for_test(&handle, test_job(46).kind)
        .enqueue(test_job(46))
        .unwrap();
    wait_for_fence_event(
        &handle,
        46,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 46),
    );

    let snapshot = handle.begin_shutdown_quiesce().unwrap();
    assert_eq!(
        snapshot.inflight.map(|inflight| inflight.token.get()),
        Some(46)
    );
    handle
        .ack_pageflip(test_job(46).token, test_job(46).transaction_id, 1)
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn forced_shutdown_abandonment_wakes_inflight_worker_without_next_submit() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(()), Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    reserve_for_test(&handle, test_job(47).kind)
        .enqueue(test_job(47))
        .unwrap();
    wait_for_fence_event(
        &handle,
        47,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 47),
    );
    reserve_for_test(&handle, test_job(48).kind)
        .enqueue(test_job(48))
        .unwrap();

    let snapshot = handle.begin_shutdown_quiesce().unwrap();
    assert_eq!(
        snapshot.queued_job.as_ref().map(|job| job.token.get()),
        Some(48)
    );
    assert_eq!(
        snapshot.inflight.map(|inflight| inflight.token.get()),
        Some(47)
    );

    let abandoned = handle.force_shutdown_abandon().unwrap();
    assert_eq!(
        abandoned.disposition,
        KmsWorkerForcedShutdownDisposition::InFlightAbandoned
    );
    assert_eq!(
        abandoned.inflight.map(|inflight| (
            inflight.token.get(),
            inflight.transaction_id.get(),
            inflight.kind
        )),
        Some((47, 47, test_job(47).kind))
    );
    let repeated = handle.force_shutdown_abandon().unwrap();
    assert!(matches!(
        repeated.disposition,
        KmsWorkerForcedShutdownDisposition::AlreadyAbandoned
            | KmsWorkerForcedShutdownDisposition::AlreadyStopped
    ));
    assert!(repeated.inflight.is_none());
    handle.join().unwrap();
    assert_eq!(*executor.submitted.lock().unwrap(), vec![47]);
}

#[test]
fn forced_shutdown_abandonment_is_idempotent_after_late_ack_stops_worker() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let job = test_job(49);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    wait_for_fence_event(
        &handle,
        49,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 49),
    );

    let snapshot = handle.begin_shutdown_quiesce().unwrap();
    assert_eq!(
        snapshot.inflight.map(|inflight| inflight.token.get()),
        Some(49)
    );
    handle
        .ack_pageflip(test_job(49).token, test_job(49).transaction_id, 1)
        .unwrap();
    for _ in 0..100 {
        if matches!(
            handle.try_reserve_admission(test_job(50).kind),
            Err(KmsWorkerAdmissionError::Stopped)
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let forced = handle.force_shutdown_abandon().unwrap();
    assert_eq!(
        forced.disposition,
        KmsWorkerForcedShutdownDisposition::AlreadyStopped
    );
    assert!(forced.inflight.is_none());
    let repeated = handle.force_shutdown_abandon().unwrap();
    assert_eq!(
        repeated.disposition,
        KmsWorkerForcedShutdownDisposition::AlreadyStopped
    );
    handle
        .ack_pageflip(test_job(49).token, test_job(49).transaction_id, 1)
        .unwrap();
    handle.join().unwrap();
    assert_eq!(handle.metrics_snapshot().duplicate_pageflip_acks, 0);
}

#[test]
fn primary_job_keeps_queued_cursor_pin_until_submission_completes() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(()), Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let cursor = test_cursor_for_worker();
    let state = AtomicCursorVisualState {
        framebuffer_id: Some(91),
        visible: true,
        ..AtomicCursorVisualState::hidden(64, 64)
    };
    let pin = cursor.pin_framebuffer_for(&state).unwrap();
    let pin_observer = pin.clone();
    let mut arbitration = NativeCursorOutputArbitration::default();
    arbitration.request(10, 1, 100);
    arbitration.request(11, 2, 100);
    let first = test_job(51);
    let first_identity = first.identity();
    reserve_for_test(&handle, test_job(51).kind)
        .enqueue(first)
        .unwrap();
    let first_submission = wait_for_fence_event(
        &handle,
        51,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 51),
    );

    let mut second = test_composited_primary_job_with_cursor(52, 91, pin);
    second.validation_base = KmsValidationBase::Predecessor(first_identity);
    reserve_for_test(
        &handle,
        AtomicCommitKind::CompositedPrimary {
            transaction_id: test_job(52).transaction_id,
            frame_id: 52,
            framebuffer_id: 91,
        },
    )
    .enqueue(second)
    .unwrap();
    assert!(pin_observer.is_job_owned());
    drop(cursor);
    assert!(pin_observer.is_job_owned());

    handle
        .ack_pageflip(test_job(51).token, test_job(51).transaction_id, 1)
        .unwrap();
    drop(first_submission);
    let second_submission = wait_for_fence_event(
        &handle,
        52,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 52),
    );
    arbitration.consume_submitted_epoch(10, 120, 200);
    assert!(arbitration.pending());
    assert_eq!(arbitration.desired_epoch(), 11);
    assert!(pin_observer.is_job_owned());
    handle
        .ack_pageflip(test_job(52).token, test_job(52).transaction_id, 1)
        .unwrap();
    drop(second_submission);
    for _ in 0..100 {
        if !pin_observer.is_job_owned() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!pin_observer.is_job_owned());
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn primary_job_preserves_exact_cursor_pin_across_busy_retry() {
    let executor = Arc::new(CursorRecordingExecutor {
        outcomes: Mutex::new(VecDeque::from([
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
            Ok(()),
        ])),
        attempts: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let cursor = test_cursor_for_worker();
    let state = AtomicCursorVisualState {
        framebuffer_id: Some(91),
        visible: true,
        ..AtomicCursorVisualState::hidden(64, 64)
    };
    let pin = cursor.pin_framebuffer_for(&state).unwrap();
    let pin_observer = pin.clone();
    reserve_for_test(&handle, test_job(53).kind)
        .enqueue(test_primary_job_with_cursor(53, 91, pin))
        .unwrap();
    wait_for_fence_event(
        &handle,
        53,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 53),
    );
    assert_eq!(*executor.attempts.lock().unwrap(), vec![(91, 91), (91, 91)]);
    assert!(pin_observer.is_job_owned());
    handle
        .ack_pageflip(test_job(53).token, test_job(53).transaction_id, 1)
        .unwrap();
    drop(cursor);
    drop(pin_observer);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn rejected_primary_job_releases_cursor_pin_once() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Err(
            oblivion_one::native::kms::AtomicKmsErrorKind::FlipRejected,
        )])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let cursor = test_cursor_for_worker();
    let state = AtomicCursorVisualState {
        framebuffer_id: Some(91),
        visible: true,
        ..AtomicCursorVisualState::hidden(64, 64)
    };
    let pin = cursor.pin_framebuffer_for(&state).unwrap();
    let pin_observer = pin.clone();
    reserve_for_test(
        &handle,
        AtomicCommitKind::CompositedPrimary {
            transaction_id: test_job(54).transaction_id,
            frame_id: 54,
            framebuffer_id: 91,
        },
    )
    .enqueue(test_composited_primary_job_with_cursor(54, 91, pin))
    .unwrap();
    let events = wait_for_fence_event(
        &handle,
        54,
        |event| matches!(event, KmsWorkerEvent::SubmitRejected { job, .. } if job.token.get() == 54),
    );
    drop(events);
    drop(cursor);
    assert!(!pin_observer.is_job_owned());
    drop(pin_observer);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn shutdown_detaches_queued_primary_cursor_pin_once() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let cursor = test_cursor_for_worker();
    let state = AtomicCursorVisualState {
        framebuffer_id: Some(91),
        visible: true,
        ..AtomicCursorVisualState::hidden(64, 64)
    };
    let pin = cursor.pin_framebuffer_for(&state).unwrap();
    let pin_observer = pin.clone();
    reserve_for_test(&handle, test_job(55).kind)
        .enqueue(test_job(55))
        .unwrap();
    wait_for_fence_event(
        &handle,
        55,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 55),
    );
    reserve_for_test(
        &handle,
        AtomicCommitKind::CompositedPrimary {
            transaction_id: test_job(56).transaction_id,
            frame_id: 56,
            framebuffer_id: 91,
        },
    )
    .enqueue(test_composited_primary_job_with_cursor(56, 91, pin))
    .unwrap();
    let snapshot = handle.begin_shutdown_quiesce().unwrap();
    drop(snapshot.queued_job);
    drop(cursor);
    assert!(!pin_observer.is_job_owned());
    handle
        .ack_pageflip(test_job(55).token, test_job(55).transaction_id, 1)
        .unwrap();
    handle.join().unwrap();
    drop(pin_observer);
}

#[derive(Debug)]
struct CursorRecordingExecutor {
    outcomes: Mutex<VecDeque<Result<(), oblivion_one::native::kms::AtomicKmsErrorKind>>>,
    attempts: Mutex<Vec<(u32, u32)>>,
}

impl KmsCommitExecutor for CursorRecordingExecutor {
    fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        let state = match &job.cursor {
            KmsCursorUpdate::Set(state) => state,
            KmsCursorUpdate::Disable | KmsCursorUpdate::Unchanged => {
                panic!("cursor recording executor requires a cursor assignment")
            }
        };
        self.attempts.lock().unwrap().push((
            state.framebuffer_id.expect("cursor framebuffer is present"),
            job.cursor_pin
                .as_ref()
                .expect("primary cursor job has a pin")
                .framebuffer_id()
                .get(),
        ));
        let result = self.outcomes.lock().unwrap().pop_front().unwrap_or(Ok(()));
        match result {
            Ok(()) => Ok(KmsWorkerSubmission {
                out_fence: None,
                omitted_properties: 0,
            }),
            Err(kind) => Err(KmsWorkerSubmitFailure::new(kind, "fake Atomic ioctl")),
        }
    }
}
