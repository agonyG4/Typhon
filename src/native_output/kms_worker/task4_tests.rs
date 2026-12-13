use super::tests::{
    fd_identity, fd_is_closed, fd_is_closed_or_reused, reserve_for_test, test_input_fence,
    test_job, wait_for_fence_event,
};
use super::thread::{KmsCommitExecutor, KmsWorkerSubmission, KmsWorkerSubmitFailure};
use super::{
    CursorSidecar, CursorSidecarCoupling, CursorSidecarMailbox, EstablishedKmsBase,
    KmsBundleOwners, KmsCommitBundleIdentity, KmsCommitJob, KmsCommitTestPolicy,
    KmsCommitWorkerHandle, KmsCursorOwner, KmsCursorUpdate, KmsPrimaryCursorPresentation,
    KmsPrimaryOwner, KmsPrimaryUpdate, KmsSubmittedOwnership, KmsTestOnlyPolicy, KmsValidationBase,
    KmsWorkerEvent, KmsWorkerFatalJob, ValidationBaseDisposition, validation_base_ready,
};
use oblivion_one::native::kms::AtomicCursorVisualState;
use std::{
    collections::VecDeque,
    os::fd::AsRawFd,
    sync::{Arc, Mutex},
    time::Duration,
};

fn fixed_target(
    job: &KmsCommitJob,
) -> oblivion_one::native::presentation_deadline::PresentationTarget {
    job.fixed_target()
        .expect("test job has a fixed reservation")
}

pub(super) fn test_sidecar(
    job: &KmsCommitJob,
    id: u64,
    coupling: CursorSidecarCoupling,
) -> CursorSidecar {
    let transaction_id = crate::native_output::OutputTransactionId::new(
        std::num::NonZeroU64::new(id.saturating_mul(100)).unwrap(),
    );
    let transaction = Arc::new(
        crate::native_output::OutputTransaction::cursor_plane_delta(
            job.output_id,
            transaction_id,
            job.output_epoch.get(),
            oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(id),
            fixed_target(job),
            oblivion_one::native::scheduler::NativeOutputPacingMode::ReactiveDouble,
            id,
            None,
            crate::native_output::OutputReleasePlan::Pageflip,
        )
        .unwrap(),
    );
    CursorSidecar {
        id: crate::native_output::presentation::plane::CursorSidecarId::new(
            std::num::NonZeroU64::new(id).unwrap(),
        ),
        transaction,
        revision: crate::native_output::presentation::plane::CursorRevision::initial(),
        assignment: crate::native_output::CursorPlaneAssignment::Atomic {
            desired_epoch: id,
            state: None,
        },
        lease: None,
        coupling,
        created_at: oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(id),
        deadline: fixed_target(job),
        crtc_id: job.crtc_id,
        test_policy: KmsTestOnlyPolicy::Skip,
        cursor_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden,
        capability_key: None,
        trace_reveal: None,
        validation_base: job.validation_base,
    }
}

#[test]
fn commit_test_policy_preserves_and_composes_component_requirements() {
    let mut policy = KmsCommitTestPolicy::from_primary(KmsTestOnlyPolicy::Required);
    policy.cursor = KmsTestOnlyPolicy::Skip;
    assert_eq!(policy.effective(), KmsTestOnlyPolicy::Required);

    let mut policy = KmsCommitTestPolicy::from_primary(KmsTestOnlyPolicy::Skip);
    policy.cursor = KmsTestOnlyPolicy::Required;
    assert_eq!(policy.effective(), KmsTestOnlyPolicy::Required);

    let policy = KmsCommitTestPolicy::from_primary(KmsTestOnlyPolicy::Skip);
    assert_eq!(policy.effective(), KmsTestOnlyPolicy::Skip);
}

#[test]
fn embedded_primary_owner_preserves_exact_component_cursor_revision() {
    let transaction_id =
        crate::native_output::OutputTransactionId::new(std::num::NonZeroU64::new(8_001).unwrap());
    let target = fixed_target(&test_job(8_001));
    let mut exact =
        crate::native_output::presentation::plane::CursorRevision::initial().advance_image();
    for _ in 0..98 {
        exact = exact.advance_motion();
    }
    let transaction = Arc::new(
        crate::native_output::OutputTransaction::composited(
            oblivion_one::core::OutputId::from_raw(1).expect("test output id"),
            transaction_id,
            1,
            oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(1),
            target,
            oblivion_one::native::scheduler::NativeOutputPacingMode::ReactiveDouble,
            1,
            1,
            1,
            crate::native_output::OutputSlotId::new(1).unwrap(),
            42,
            Some(crate::native_output::CursorPlaneAssignment::Atomic {
                desired_epoch: 100,
                state: Some(AtomicCursorVisualState::hidden(64, 64)),
            }),
            oblivion_one::compositor::CompositorFrameBatchId::new(
                std::num::NonZeroU64::new(1).unwrap(),
            ),
        )
        .unwrap(),
    );
    let owners = KmsBundleOwners::for_transaction(
        crate::native_output::runtime::AtomicCommitKind::CompositedPrimary {
            transaction_id,
            frame_id: 1,
            framebuffer_id: 42,
        },
        transaction,
        Some(exact),
        None,
    )
    .unwrap();

    assert_eq!(owners.cursor().unwrap().revision, exact);
    assert_ne!(
        owners.cursor().unwrap().revision,
        crate::native_output::presentation::plane::CursorRevision::from_legacy_epoch(
            std::num::NonZeroU64::new(100).unwrap(),
        )
    );
    let visibility_only = exact.advance_visibility();
    assert!(visibility_only.strictly_newer_than(exact));
}

fn test_cursor_job(token: u64) -> KmsCommitJob {
    let mut job = test_job(token);
    job.kind = crate::native_output::runtime::AtomicCommitKind::PlaneDelta {
        transaction_id: job.transaction_id,
        cursor_epoch: token,
        framebuffer_id: Some(42),
    };
    job.primary = KmsPrimaryUpdate::Unchanged;
    job.cursor = KmsCursorUpdate::Disable;
    job.test_policy.cursor = KmsTestOnlyPolicy::Required;
    job
}

fn offer_sidecar(
    handle: &KmsCommitWorkerHandle,
    mut sidecar: CursorSidecar,
) -> Option<CursorSidecar> {
    for _ in 0..1_000 {
        match handle.offer_cursor_sidecar(sidecar) {
            Ok(replaced) => return replaced,
            Err(error) if error.reason == super::KmsWorkerAdmissionError::AdmissionContention => {
                sidecar = *error.sidecar;
                std::thread::yield_now();
            }
            Err(error) => panic!("sidecar offer failed: {:?}", error.reason),
        }
    }
    panic!("sidecar offer remained contended")
}

fn two_owner_job(
    token: u64,
) -> (
    KmsCommitJob,
    crate::native_output::OutputTransactionId,
    crate::native_output::OutputTransactionId,
) {
    let mut job = test_job(token);
    let primary_id = job.transaction_id;
    let cursor_id = crate::native_output::OutputTransactionId::new(
        std::num::NonZeroU64::new(token.saturating_mul(10)).unwrap(),
    );
    let transaction = |id, epoch| {
        Arc::new(
            crate::native_output::OutputTransaction::cursor_plane_delta(
                job.output_id,
                id,
                1,
                oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(0),
                fixed_target(&job),
                oblivion_one::native::scheduler::NativeOutputPacingMode::ReactiveDouble,
                epoch,
                None,
                crate::native_output::OutputReleasePlan::Pageflip,
            )
            .unwrap(),
        )
    };
    job.owners = KmsBundleOwners::new(
        Some(KmsPrimaryOwner {
            transaction: transaction(primary_id, token),
            trace_reveal: None,
        }),
        Some(KmsCursorOwner {
            transaction: transaction(cursor_id, token.saturating_mul(10)),
            sidecar_id: None,
            revision: crate::native_output::presentation::plane::CursorRevision::initial(),
            capability_key: None,
            trace_reveal: None,
        }),
    )
    .unwrap();
    (job, primary_id, cursor_id)
}

fn assert_two_owners(
    job: &KmsCommitJob,
    primary_id: crate::native_output::OutputTransactionId,
    cursor_id: crate::native_output::OutputTransactionId,
) {
    assert_eq!(job.owners.primary_transaction_id(), Some(primary_id));
    assert_eq!(job.owners.cursor_transaction_id(), Some(cursor_id));
}

#[test]
fn validation_base_disposition_requires_the_exact_established_bundle() {
    let predecessor = test_job(333).identity();
    let other = test_job(334).identity();

    assert_eq!(
        validation_base_ready(
            EstablishedKmsBase::Bundle(predecessor),
            KmsValidationBase::Predecessor(predecessor),
        ),
        ValidationBaseDisposition::Ready
    );
    assert_eq!(
        validation_base_ready(
            EstablishedKmsBase::Bundle(other),
            KmsValidationBase::Predecessor(predecessor),
        ),
        ValidationBaseDisposition::Invalidated
    );
    assert_eq!(
        validation_base_ready(
            EstablishedKmsBase::Pending(predecessor),
            KmsValidationBase::Predecessor(predecessor),
        ),
        ValidationBaseDisposition::Wait
    );
}

#[test]
fn dependent_cursor_waits_for_the_exact_predecessor_pageflip_before_testing() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let predecessor = test_job(335);
    let predecessor_identity = predecessor.identity();
    let predecessor_token = predecessor.token;
    let predecessor_transaction = predecessor.transaction_id;
    let mut cursor = test_cursor_job(336);
    cursor.validation_base = KmsValidationBase::Predecessor(predecessor_identity);

    reserve_for_test(&handle, predecessor.kind)
        .enqueue(predecessor)
        .unwrap();
    let predecessor_events = wait_for_fence_event(
        &handle,
        335,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 335),
    );
    reserve_for_test(&handle, cursor.kind)
        .enqueue(cursor)
        .unwrap();
    std::thread::sleep(Duration::from_millis(10));
    assert!(
        !executor
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.framebuffer_id == 0)
    );

    handle
        .ack_pageflip(predecessor_token, predecessor_transaction, 1)
        .unwrap();
    handle.set_established_presented_base(
        crate::native_output::presentation::plane::PlaneStateRevision::new(
            std::num::NonZeroU64::new(2).unwrap(),
        ),
        1,
        7,
    );
    let cursor_events = wait_for_fence_event(
        &handle,
        336,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 336),
    );
    assert!(
        executor
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.framebuffer_id == 0 && request.test_only)
    );
    handle
        .ack_pageflip(
            test_cursor_job(336).token,
            test_cursor_job(336).transaction_id,
            1,
        )
        .unwrap();
    drop((predecessor_events, cursor_events));
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn stale_presented_validation_base_is_returned_before_test_or_submit() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    handle.set_established_presented_base(
        crate::native_output::presentation::plane::PlaneStateRevision::new(
            std::num::NonZeroU64::new(2).unwrap(),
        ),
        1,
        7,
    );
    let mut job = test_cursor_job(3361);
    job.validation_base = KmsValidationBase::Presented {
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        snapshot: crate::native_output::presentation::plane::PresentedPlaneSnapshot::legacy(None),
        output_generation: 1,
        crtc_id: 7,
    };
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    wait_for_fence_event(&handle, 3361, |event| {
        matches!(
            event,
            KmsWorkerEvent::ValidationBaseInvalidated { job, reason, .. }
                if job.token.get() == 3361
                    && *reason == super::thread::ValidationBaseInvalidationReason::PresentedRevisionChanged
        )
    });
    let requests = executor.requests.lock().unwrap();
    assert!(!requests.iter().any(|request| request.framebuffer_id == 0));
    drop(requests);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn reseeded_presented_base_admits_the_next_output_epoch() {
    // A runtime modeset rebases the presented planes without restarting the
    // worker; the worker must take the new epoch's base or every job of that
    // epoch is invalidated and re-planned forever.
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let revision = |value| {
        crate::native_output::presentation::plane::PlaneStateRevision::new(
            std::num::NonZeroU64::new(value).unwrap(),
        )
    };
    handle.set_established_presented_base(revision(2), 1, 7);
    let mut snapshot =
        crate::native_output::presentation::plane::PresentedPlaneSnapshot::legacy(None);
    snapshot.revision = revision(3);
    handle.set_established_presented_base(revision(3), 2, 7);
    let mut job = test_cursor_job(3362);
    job.output_epoch = crate::native_output::OutputEpochId::new(2).expect("nonzero epoch");
    job.validation_base = KmsValidationBase::Presented {
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        snapshot,
        output_generation: 2,
        crtc_id: 7,
    };
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    wait_for_fence_event(
        &handle,
        3362,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 3362),
    );
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn rejected_predecessor_returns_dependent_cursor_before_test_or_submit() {
    let executor = Arc::new(RecordingExecutor {
        test_outcomes: Mutex::new(VecDeque::from([Err(
            oblivion_one::native::kms::AtomicKmsErrorKind::TestOnlyRejected,
        )])),
        submit_outcomes: Mutex::new(VecDeque::from([Ok(())])),
        requests: Mutex::new(Vec::new()),
        real_input_fence_fds: Mutex::new(Vec::new()),
        real_input_fence_open: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let mut predecessor = required_direct_test_job(337);
    predecessor.validation_base = KmsValidationBase::Presented {
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        snapshot: crate::native_output::presentation::plane::PresentedPlaneSnapshot::legacy(None),
        output_generation: 1,
        crtc_id: 7,
    };
    let predecessor_identity = predecessor.identity();
    let mut cursor = test_cursor_job(338);
    cursor.validation_base = KmsValidationBase::Predecessor(predecessor_identity);

    let pause = handle.pause_after_dequeue_for_test();
    reserve_for_test(&handle, predecessor.kind)
        .enqueue(predecessor)
        .unwrap();
    pause.wait_until_selected();
    reserve_for_test(&handle, cursor.kind)
        .enqueue(cursor)
        .unwrap();
    pause.release();
    let events = wait_for_fence_event(&handle, 338, |event| {
        matches!(
            event,
            KmsWorkerEvent::ValidationBaseInvalidated { job, .. }
                if job.token.get() == 338
        )
    });
    let requests = executor.requests.lock().unwrap().clone();
    assert!(requests.iter().any(|request| request.test_only));
    assert!(!requests.iter().any(|request| !request.test_only));
    assert!(!requests.iter().any(|request| request.framebuffer_id == 0));
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn permanently_rejected_predecessor_invalidates_dependent_before_test_or_submit() {
    let executor = Arc::new(RecordingExecutor {
        test_outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submit_outcomes: Mutex::new(VecDeque::from([Err(
            oblivion_one::native::kms::AtomicKmsErrorKind::FlipRejected,
        )])),
        requests: Mutex::new(Vec::new()),
        real_input_fence_fds: Mutex::new(Vec::new()),
        real_input_fence_open: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let predecessor = required_direct_test_job(3381);
    let predecessor_identity = predecessor.identity();
    let mut cursor = test_cursor_job(3382);
    cursor.validation_base = KmsValidationBase::Predecessor(predecessor_identity);
    let pause = handle.pause_after_dequeue_for_test();
    reserve_for_test(&handle, predecessor.kind)
        .enqueue(predecessor)
        .unwrap();
    pause.wait_until_selected();
    reserve_for_test(&handle, cursor.kind)
        .enqueue(cursor)
        .unwrap();
    pause.release();
    wait_for_fence_event(&handle, 3382, |event| {
        matches!(
            event,
            KmsWorkerEvent::ValidationBaseInvalidated { job, .. }
                if job.token.get() == 3382
        )
    });
    assert!(
        !executor
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.framebuffer_id == 0)
    );
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn busy_exhausted_predecessor_invalidates_dependent_before_test_or_submit() {
    let executor = Arc::new(RecordingExecutor {
        test_outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submit_outcomes: Mutex::new(VecDeque::from([
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
            Err(oblivion_one::native::kms::AtomicKmsErrorKind::Busy),
        ])),
        requests: Mutex::new(Vec::new()),
        real_input_fence_fds: Mutex::new(Vec::new()),
        real_input_fence_open: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let predecessor = required_direct_test_job(3383);
    let predecessor_identity = predecessor.identity();
    let mut cursor = test_cursor_job(3384);
    cursor.validation_base = KmsValidationBase::Predecessor(predecessor_identity);
    let pause = handle.pause_after_dequeue_for_test();
    reserve_for_test(&handle, predecessor.kind)
        .enqueue(predecessor)
        .unwrap();
    pause.wait_until_selected();
    reserve_for_test(&handle, cursor.kind)
        .enqueue(cursor)
        .unwrap();
    pause.release();
    wait_for_fence_event(&handle, 3384, |event| {
        matches!(
            event,
            KmsWorkerEvent::ValidationBaseInvalidated { job, .. }
                if job.token.get() == 3384
        )
    });
    assert!(
        !executor
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.framebuffer_id == 0)
    );
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn mismatched_pageflip_identity_invalidates_dependents_without_releasing_the_inflight_job() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let predecessor = test_job(3391);
    let predecessor_identity = predecessor.identity();
    let mut cursor = test_cursor_job(3392);
    cursor.validation_base = KmsValidationBase::Predecessor(predecessor_identity);
    let predecessor_transaction = predecessor.transaction_id;

    reserve_for_test(&handle, predecessor.kind)
        .enqueue(predecessor)
        .unwrap();
    wait_for_fence_event(
        &handle,
        3391,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 3391),
    );
    reserve_for_test(&handle, cursor.kind)
        .enqueue(cursor)
        .unwrap();

    let mut wrong = predecessor_identity;
    wrong.crtc_id = wrong.crtc_id.saturating_add(1);
    let error = handle.ack_pageflip_identity(wrong, predecessor_transaction);
    assert_eq!(error, Err(super::thread::KmsWorkerAckError::CrtcMismatch));
    let events = wait_for_fence_event(&handle, 3392, |event| {
        matches!(
            event,
            KmsWorkerEvent::ValidationBaseInvalidated { job, .. }
                if job.token.get() == 3392
        )
    });
    assert!(
        !executor
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.framebuffer_id == 0)
    );
    assert!(handle.inflight());
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn explicit_predecessor_replacement_returns_dependent_before_test_or_submit() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let predecessor = test_job(3393);
    let predecessor_identity = predecessor.identity();
    let mut cursor = test_cursor_job(3394);
    cursor.validation_base = KmsValidationBase::Predecessor(predecessor_identity);

    reserve_for_test(&handle, predecessor.kind)
        .enqueue(predecessor)
        .unwrap();
    wait_for_fence_event(
        &handle,
        3393,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 3393),
    );
    reserve_for_test(&handle, cursor.kind)
        .enqueue(cursor)
        .unwrap();
    handle.invalidate_validation_base(
        predecessor_identity,
        super::thread::ValidationBaseInvalidationReason::PredecessorTerminal,
    );
    wait_for_fence_event(&handle, 3394, |event| {
        matches!(
            event,
            KmsWorkerEvent::ValidationBaseInvalidated { job, .. }
                if job.token.get() == 3394
        )
    });
    assert!(
        !executor
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.framebuffer_id == 0)
    );
    assert!(handle.inflight());
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn rejection_event_retains_both_logical_bundle_owners() {
    let (job, primary_id, cursor_id) = two_owner_job(33);
    let event = KmsWorkerEvent::TestRejected {
        job,
        error: oblivion_one::native::kms::AtomicKmsError::new(
            oblivion_one::native::kms::AtomicKmsErrorKind::TestOnlyRejected,
            "test",
        ),
    };

    let KmsWorkerEvent::TestRejected { job, .. } = event else {
        unreachable!();
    };
    assert_two_owners(&job, primary_id, cursor_id);
}

#[test]
fn terminal_worker_transports_preserve_both_bundle_owners() {
    let error = || {
        oblivion_one::native::kms::AtomicKmsError::new(
            oblivion_one::native::kms::AtomicKmsErrorKind::FlipRejected,
            "test",
        )
    };
    let (job, primary_id, cursor_id) = two_owner_job(331);
    let submitted =
        KmsSubmittedOwnership {
            job,
            out_fence: None,
            planned_worker_wake_at:
                oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(0),
            actual_worker_wait_returned_at:
                oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(0),
            submit_started_at:
                oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(1),
            submit_returned_at:
                oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(2),
            queue_residency_ns: 1,
            submit_wake_lateness_ns: Some(0),
            pre_submit_duration_ns: 0,
            ioctl_duration_ns: 1,
            dispatch_duration_ns: 1,
            submission_budget_ns: Some(1),
            dispatch_tail_observation: None,
        };
    assert_two_owners(&submitted.job, primary_id, cursor_id);

    let (job, _, _) = two_owner_job(331);
    let KmsWorkerEvent::SubmitRejected { job, .. } = (KmsWorkerEvent::SubmitRejected {
        job,
        error: error(),
    }) else {
        unreachable!();
    };
    assert_two_owners(&job, primary_id, cursor_id);

    let (job, _, _) = two_owner_job(331);
    let KmsWorkerEvent::BusyExhausted { job, .. } = (KmsWorkerEvent::BusyExhausted {
        job,
        error: error(),
    }) else {
        unreachable!();
    };
    assert_two_owners(&job, primary_id, cursor_id);

    let (job, _, _) = two_owner_job(331);
    let KmsWorkerEvent::Quiesced { returned_jobs, .. } = (KmsWorkerEvent::Quiesced {
        returned_jobs: vec![job],
        returned_sidecar: None,
    }) else {
        unreachable!();
    };
    assert_two_owners(&returned_jobs[0], primary_id, cursor_id);

    let (job, _, _) = two_owner_job(331);
    let fatal = KmsWorkerFatalJob {
        job,
        uncertain_submit: true,
    };
    assert_two_owners(&fatal.job, primary_id, cursor_id);
}

#[test]
fn changed_cursor_property_requires_an_exact_cursor_owner() {
    let (mut job, _, _) = two_owner_job(332);
    let primary = job.owners.primary().cloned().unwrap();
    let transaction = Arc::clone(&primary.transaction);
    job.owners = KmsBundleOwners::new(Some(primary), None).unwrap();
    job.cursor = KmsCursorUpdate::Disable;

    assert_eq!(
        job.validate_against(&transaction),
        Err(super::KmsCommitPayloadError::MissingCursorOwner)
    );
}

#[test]
fn cursor_job_keeps_immutable_presented_or_predecessor_validation_base() {
    let job = test_job(3321);
    assert!(matches!(
        job.validation_base,
        KmsValidationBase::Presented { .. }
    ));
    let predecessor = KmsCommitBundleIdentity {
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        id: job.bundle_id,
        token: job.token,
        output_generation: job.output_epoch.get(),
        crtc_id: job.crtc_id,
        primary_transaction_id: Some(job.transaction_id),
        cursor_transaction_id: None,
        overlay_transaction_id: None,
    };
    assert_ne!(
        KmsValidationBase::Presented {
            output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
            snapshot: crate::native_output::presentation::plane::PresentedPlaneSnapshot::legacy(
                None,
            ),
            output_generation: 1,
            crtc_id: 7,
        },
        KmsValidationBase::Predecessor(predecessor)
    );
}

#[test]
fn predecessor_validation_base_must_match_job_output_identity() {
    let mut job = test_job(3322);
    job.validation_base = KmsValidationBase::Predecessor(KmsCommitBundleIdentity {
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
        id: job.bundle_id,
        token: job.token,
        output_generation: job.output_epoch.get(),
        crtc_id: job.crtc_id + 1,
        primary_transaction_id: Some(job.transaction_id),
        cursor_transaction_id: None,
        overlay_transaction_id: None,
    });
    let transaction = crate::native_output::OutputTransaction::cursor_plane_delta(
        job.output_id,
        job.transaction_id,
        job.output_epoch.get(),
        oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(0),
        fixed_target(&job),
        oblivion_one::native::scheduler::NativeOutputPacingMode::ReactiveDouble,
        1,
        None,
        crate::native_output::OutputReleasePlan::Pageflip,
    )
    .unwrap();
    assert_eq!(
        job.validate_against(&transaction),
        Err(super::KmsCommitPayloadError::ValidationBaseMismatch)
    );
}

#[test]
fn identical_backend_generations_do_not_alias_across_logical_outputs() {
    let first = test_job(333).identity();
    let mut second_job = test_job(333);
    second_job.output_id = oblivion_one::core::OutputId::from_raw(2).expect("nonzero output id");
    let second = second_job.identity();

    assert_ne!(first, second);
}

#[test]
fn sidecar_offered_before_freeze_is_attached_to_exact_primary_bundle() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let job = test_job(333);
    let token = job.token;
    let transaction_id = job.transaction_id;
    let pause = handle.pause_collecting_sidecar_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    pause.wait_until_selected();
    let sidecar = test_sidecar(&test_job(333), 900, CursorSidecarCoupling::Independent);
    let sidecar_id = sidecar.id;
    assert!(offer_sidecar(&handle, sidecar).is_none());
    pause.release();

    let events = wait_for_fence_event(&handle, 333, |event| {
        matches!(event, KmsWorkerEvent::Submitted { .. })
    });
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if matches!(ownership.job.cursor, KmsCursorUpdate::Disable)
                && ownership.job.owners.cursor().and_then(|owner| owner.sidecar_id)
                    == Some(sidecar_id)
    )));
    handle.ack_pageflip(token, transaction_id, 1).unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn sidecar_offered_before_primary_dequeue_is_attached() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let job = test_job(339);
    let token = job.token;
    let transaction_id = job.transaction_id;
    let sidecar = test_sidecar(&job, 908, CursorSidecarCoupling::Independent);
    let id = sidecar.id;
    let expected_identity = KmsCommitBundleIdentity {
        cursor_transaction_id: Some(sidecar.transaction.id()),
        ..job.identity()
    };
    let freeze_pause = handle.pause_after_freeze_for_test();
    offer_sidecar(&handle, sidecar);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    freeze_pause.wait_until_selected();
    assert_eq!(
        handle.pending_bundle_snapshot(1, 7),
        Some(super::PendingBundleSnapshot::Frozen(expected_identity))
    );
    freeze_pause.release();

    let events = wait_for_fence_event(&handle, 339, |event| {
        matches!(event, KmsWorkerEvent::Submitted { .. })
    });
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.owners.cursor().and_then(|owner| owner.sidecar_id) == Some(id)
                && ownership.job.identity() == expected_identity
    )));
    handle.ack_pageflip(token, transaction_id, 1).unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn primary_without_sidecar_publishes_its_frozen_identity() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let job = test_job(338);
    let identity = job.identity();
    let token = job.token;
    let transaction_id = job.transaction_id;
    let freeze_pause = handle.pause_after_freeze_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    freeze_pause.wait_until_selected();
    assert_eq!(
        handle.pending_bundle_snapshot(1, 7),
        Some(super::PendingBundleSnapshot::Frozen(identity))
    );
    freeze_pause.release();
    wait_for_fence_event(&handle, 338, |event| {
        matches!(event, KmsWorkerEvent::Submitted { .. })
    });
    handle.ack_pageflip(token, transaction_id, 1).unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn attachable_primary_is_one_exact_pre_freeze_snapshot() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let (job, primary_id, _) = two_owner_job(340);
    let token = job.token;
    let target = fixed_target(&job);
    let pause = handle.pause_after_dequeue_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    pause.wait_until_selected();

    let attachable = handle
        .attachable_primary(1, 7, target)
        .expect("pre-freeze primary must be attachable");
    assert_eq!(attachable.transaction_id, primary_id);
    assert_eq!(attachable.output_generation, 1);
    assert_eq!(attachable.crtc_id, 7);
    assert_eq!(attachable.target, target);

    let frozen = handle.pause_after_freeze_for_test();
    pause.release();
    frozen.wait_until_selected();
    assert!(handle.attachable_primary(1, 7, target).is_none());
    frozen.release();
    wait_for_fence_event(&handle, 340, |event| {
        matches!(event, KmsWorkerEvent::Submitted { .. })
    });
    handle.ack_pageflip(token, primary_id, 1).unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn embedded_cursor_primary_is_attachable_and_exposes_exact_bundle_identity() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let first = test_job(343);
    let first_identity = first.identity();
    let first_token = first.token;
    let first_transaction = first.transaction_id;
    reserve_for_test(&handle, first.kind)
        .enqueue(first)
        .unwrap();
    wait_for_fence_event(
        &handle,
        343,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token == first_token),
    );

    let (mut primary, _, _) = two_owner_job(344);
    primary.validation_base = KmsValidationBase::Predecessor(first_identity);
    primary.cursor = KmsCursorUpdate::Set(AtomicCursorVisualState {
        visible: true,
        framebuffer_id: Some(344),
        ..AtomicCursorVisualState::hidden(64, 64)
    });
    let primary_identity = primary.identity();
    let primary_transaction = primary.transaction_id;
    reserve_for_test(&handle, primary.kind)
        .enqueue(primary)
        .unwrap();

    let attachable = handle
        .attachable_primary(1, 7, fixed_target(&test_job(344)))
        .expect("embedded cursor primary must remain attachable");
    assert_eq!(attachable.transaction_id, primary_transaction);
    assert_eq!(attachable.bundle_identity, primary_identity);
    assert_eq!(
        attachable.validation_base,
        KmsValidationBase::Predecessor(first_identity)
    );
    assert_eq!(
        handle.pending_bundle_snapshot(1, 7),
        Some(super::PendingBundleSnapshot::InFlight(first_identity))
    );

    handle
        .ack_pageflip(first_token, first_transaction, 1)
        .unwrap();
    wait_for_fence_event(
        &handle,
        344,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.identity() == primary_identity),
    );
    handle
        .ack_pageflip(primary_identity.token, primary_transaction, 1)
        .unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn queued_primary_snapshot_carries_its_own_validation_base() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let predecessor = test_job(345);
    let predecessor_identity = predecessor.identity();
    let predecessor_token = predecessor.token;
    let predecessor_transaction = predecessor.transaction_id;
    reserve_for_test(&handle, predecessor.kind)
        .enqueue(predecessor)
        .unwrap();
    wait_for_fence_event(
        &handle,
        345,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token == predecessor_token),
    );

    let (mut primary, _, _) = two_owner_job(346);
    primary.validation_base = KmsValidationBase::Predecessor(predecessor_identity);
    let primary_identity = primary.identity();
    reserve_for_test(&handle, primary.kind)
        .enqueue(primary)
        .unwrap();
    let attachable = handle
        .attachable_primary(1, 7, fixed_target(&test_job(346)))
        .expect("queued primary must be attachable");
    assert_eq!(attachable.bundle_identity, primary_identity);
    assert_eq!(
        attachable.validation_base,
        KmsValidationBase::Predecessor(predecessor_identity)
    );

    handle
        .ack_pageflip(predecessor_token, predecessor_transaction, 1)
        .unwrap();
    wait_for_fence_event(
        &handle,
        346,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.identity() == primary_identity),
    );
    handle
        .ack_pageflip(
            primary_identity.token,
            primary_identity.primary_transaction_id.unwrap(),
            1,
        )
        .unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn newer_sidecar_replaces_embedded_cursor_before_freeze() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let (mut job, primary_id, _) = two_owner_job(341);
    let token = job.token;
    let mut embedded = AtomicCursorVisualState::hidden(64, 64);
    embedded.visible = true;
    embedded.framebuffer_id = Some(71);
    embedded.image_generation = 1;
    job.cursor = KmsCursorUpdate::Set(embedded.clone());

    let pause = handle.pause_collecting_sidecar_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    pause.wait_until_selected();
    let mut sidecar = test_sidecar(&test_job(341), 912, CursorSidecarCoupling::Independent);
    let sidecar_id = sidecar.id;
    let mut newer = embedded.clone();
    newer.x = 1;
    sidecar.revision =
        crate::native_output::presentation::plane::CursorRevision::initial().advance_motion();
    sidecar.assignment = crate::native_output::CursorPlaneAssignment::Atomic {
        desired_epoch: 2,
        state: Some(newer.clone()),
    };
    assert!(offer_sidecar(&handle, sidecar).is_none());
    pause.release();

    let events = wait_for_fence_event(&handle, 341, |event| {
        matches!(event, KmsWorkerEvent::Submitted { .. })
    });
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.owners.cursor().and_then(|owner| owner.sidecar_id) == Some(sidecar_id)
                && ownership.job.cursor == KmsCursorUpdate::Set(newer.clone())
    )));
    handle.ack_pageflip(token, primary_id, 1).unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn late_bound_bundle_identity_is_published_before_dependents_observe_it() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let (mut primary, primary_id, _) = two_owner_job(914);
    let mut embedded = AtomicCursorVisualState::hidden(64, 64);
    embedded.visible = true;
    embedded.framebuffer_id = Some(914);
    embedded.image_generation = 1;
    primary.cursor = KmsCursorUpdate::Set(embedded.clone());
    let old_identity = primary.identity();
    let mut sidecar = test_sidecar(&primary, 9141, CursorSidecarCoupling::Independent);
    sidecar.revision =
        crate::native_output::presentation::plane::CursorRevision::initial().advance_motion();
    let mut replacement = embedded;
    replacement.x = 3;
    replacement.image_generation = 2;
    sidecar.assignment = crate::native_output::CursorPlaneAssignment::Atomic {
        desired_epoch: 2,
        state: Some(replacement),
    };
    let replacement_transaction = sidecar.transaction.id();

    let dequeue_pause = handle.pause_after_dequeue_for_test();
    let frozen_pause = handle.pause_after_freeze_for_test();
    let primary_kind = primary.kind;
    reserve_for_test(&handle, primary_kind)
        .enqueue(primary)
        .unwrap();
    dequeue_pause.wait_until_selected();

    assert!(offer_sidecar(&handle, sidecar).is_none());
    dequeue_pause.release();
    frozen_pause.wait_until_selected();

    let replaced_identity = KmsCommitBundleIdentity {
        cursor_transaction_id: Some(replacement_transaction),
        ..old_identity
    };
    assert_eq!(
        handle.pending_bundle_snapshot(1, 7),
        Some(super::PendingBundleSnapshot::Frozen(replaced_identity))
    );

    let mut dependent = test_cursor_job(9142);
    dependent.validation_base = KmsValidationBase::Predecessor(replaced_identity);
    let dependent_kind = dependent.kind;
    let dependent_token = dependent.token;
    let dependent_transaction = dependent.transaction_id;
    reserve_for_test(&handle, dependent_kind)
        .enqueue(dependent)
        .unwrap();
    frozen_pause.release();

    let primary_events = wait_for_fence_event(
        &handle,
        914,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 914),
    );
    assert!(primary_events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.identity() == replaced_identity
    )));
    handle
        .ack_pageflip_identity(replaced_identity, primary_id)
        .unwrap();

    let dependent_events = wait_for_fence_event(
        &handle,
        9142,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 9142),
    );
    assert!(dependent_events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.validation_base == KmsValidationBase::Predecessor(replaced_identity)
    )));
    handle
        .ack_pageflip(dependent_token, dependent_transaction, 1)
        .unwrap();
    drop((primary_events, dependent_events));
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn mutable_pre_freeze_primary_does_not_publish_a_predecessor_identity() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let (mut primary, primary_id, _) = two_owner_job(921);
    let mut embedded = AtomicCursorVisualState::hidden(64, 64);
    embedded.visible = true;
    embedded.framebuffer_id = Some(921);
    embedded.image_generation = 1;
    primary.cursor = KmsCursorUpdate::Set(embedded.clone());
    let old_identity = primary.identity();
    let mut sidecar = test_sidecar(&primary, 9211, CursorSidecarCoupling::Independent);
    sidecar.revision =
        crate::native_output::presentation::plane::CursorRevision::initial().advance_motion();
    let mut replacement = embedded;
    replacement.x = 4;
    replacement.image_generation = 2;
    sidecar.assignment = crate::native_output::CursorPlaneAssignment::Atomic {
        desired_epoch: 2,
        state: Some(replacement),
    };
    let collecting_pause = handle.pause_collecting_sidecar_for_test();
    let frozen_pause = handle.pause_after_freeze_for_test();
    reserve_for_test(&handle, primary.kind)
        .enqueue(primary)
        .unwrap();
    collecting_pause.wait_until_selected();

    let pre_freeze_snapshot = handle.pending_bundle_snapshot(1, 7);
    assert!(offer_sidecar(&handle, sidecar).is_none());
    collecting_pause.release();
    frozen_pause.wait_until_selected();

    assert!(matches!(
        pre_freeze_snapshot,
        Some(super::PendingBundleSnapshot::MutablePreFreeze {
            primary_transaction_id
        }) if primary_transaction_id == primary_id
    ));

    let final_identity = KmsCommitBundleIdentity {
        cursor_transaction_id: Some(crate::native_output::OutputTransactionId::new(
            std::num::NonZeroU64::new(921100).unwrap(),
        )),
        ..old_identity
    };
    assert_eq!(
        handle.pending_bundle_snapshot(1, 7),
        Some(super::PendingBundleSnapshot::Frozen(final_identity))
    );

    let mut dependent = test_cursor_job(9212);
    dependent.validation_base = KmsValidationBase::Predecessor(final_identity);
    let dependent_token = dependent.token;
    let dependent_transaction = dependent.transaction_id;
    reserve_for_test(&handle, dependent.kind)
        .enqueue(dependent)
        .unwrap();
    frozen_pause.release();

    let primary_events = wait_for_fence_event(
        &handle,
        921,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.identity() == final_identity),
    );
    handle
        .ack_pageflip_identity(final_identity, primary_id)
        .unwrap();
    let dependent_events = wait_for_fence_event(
        &handle,
        9212,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token == dependent_token),
    );
    assert!(dependent_events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.validation_base == KmsValidationBase::Predecessor(final_identity)
    )));
    handle
        .ack_pageflip(dependent_token, dependent_transaction, 1)
        .unwrap();
    drop((primary_events, dependent_events));
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn disabling_sidecar_replaces_hardware_delivery_as_one_owner_unit() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let (mut primary, primary_id, _) = two_owner_job(915);
    primary.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware;
    primary.cursor = KmsCursorUpdate::Set(AtomicCursorVisualState {
        visible: true,
        framebuffer_id: Some(915),
        ..AtomicCursorVisualState::hidden(64, 64)
    });
    let mut sidecar = test_sidecar(&primary, 9151, CursorSidecarCoupling::Independent);
    sidecar.revision =
        crate::native_output::presentation::plane::CursorRevision::initial().advance_motion();
    sidecar.assignment = crate::native_output::CursorPlaneAssignment::Disabled;
    sidecar.test_policy = KmsTestOnlyPolicy::Required;
    sidecar.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden;
    let sidecar_id = sidecar.id;
    let pause = handle.pause_collecting_sidecar_for_test();
    let primary_kind = primary.kind;
    reserve_for_test(&handle, primary_kind)
        .enqueue(primary)
        .unwrap();
    pause.wait_until_selected();

    assert!(offer_sidecar(&handle, sidecar).is_none());
    pause.release();

    let events = wait_for_fence_event(
        &handle,
        915,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 915),
    );
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.cursor == KmsCursorUpdate::Disable
                && ownership.job.cursor_delivery
                    == crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden
                && ownership.job.owners.cursor().and_then(|owner| owner.sidecar_id)
                    == Some(sidecar_id)
                && ownership.job.test_policy.effective() == KmsTestOnlyPolicy::Required
    )));
    let identity = events.iter().find_map(|event| {
        if let KmsWorkerEvent::Submitted { ownership } = event {
            Some(ownership.job.identity())
        } else {
            None
        }
    });
    handle
        .ack_pageflip_identity(identity.expect("submitted sidecar identity"), primary_id)
        .unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn visible_sidecar_replaces_hidden_delivery_as_one_owner_unit() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let (mut primary, primary_id, _) = two_owner_job(916);
    primary.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden;
    primary.cursor = KmsCursorUpdate::Disable;
    let mut sidecar = test_sidecar(&primary, 9161, CursorSidecarCoupling::Independent);
    sidecar.revision =
        crate::native_output::presentation::plane::CursorRevision::initial().advance_motion();
    sidecar.assignment = crate::native_output::CursorPlaneAssignment::Atomic {
        desired_epoch: 2,
        state: Some(AtomicCursorVisualState {
            visible: true,
            framebuffer_id: Some(9161),
            ..AtomicCursorVisualState::hidden(64, 64)
        }),
    };
    sidecar.test_policy = KmsTestOnlyPolicy::Required;
    sidecar.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware;
    let sidecar_id = sidecar.id;
    let pause = handle.pause_collecting_sidecar_for_test();
    let primary_kind = primary.kind;
    reserve_for_test(&handle, primary_kind)
        .enqueue(primary)
        .unwrap();
    pause.wait_until_selected();

    assert!(offer_sidecar(&handle, sidecar).is_none());
    pause.release();

    let events = wait_for_fence_event(
        &handle,
        916,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 916),
    );
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if matches!(&ownership.job.cursor, KmsCursorUpdate::Set(state) if state.visible)
                && ownership.job.cursor_delivery
                    == crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware
                && ownership.job.owners.cursor().and_then(|owner| owner.sidecar_id)
                    == Some(sidecar_id)
                && ownership.job.test_policy.effective() == KmsTestOnlyPolicy::Required
    )));
    let identity = events.iter().find_map(|event| {
        if let KmsWorkerEvent::Submitted { ownership } = event {
            Some(ownership.job.identity())
        } else {
            None
        }
    });
    handle
        .ack_pageflip_identity(identity.expect("submitted sidecar identity"), primary_id)
        .unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn sidecar_replacement_publishes_its_exact_test_policy() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let (mut primary, primary_id, _) = two_owner_job(917);
    primary.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware;
    primary.cursor = KmsCursorUpdate::Set(AtomicCursorVisualState {
        visible: true,
        framebuffer_id: Some(917),
        ..AtomicCursorVisualState::hidden(64, 64)
    });
    primary.test_policy.primary = KmsTestOnlyPolicy::Required;
    let mut sidecar = test_sidecar(&primary, 9171, CursorSidecarCoupling::Independent);
    sidecar.revision =
        crate::native_output::presentation::plane::CursorRevision::initial().advance_motion();
    sidecar.assignment = crate::native_output::CursorPlaneAssignment::Atomic {
        desired_epoch: 2,
        state: Some(AtomicCursorVisualState {
            visible: true,
            framebuffer_id: Some(9171),
            ..AtomicCursorVisualState::hidden(64, 64)
        }),
    };
    sidecar.test_policy = KmsTestOnlyPolicy::Skip;
    sidecar.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware;
    let pause = handle.pause_collecting_sidecar_for_test();
    let primary_kind = primary.kind;
    reserve_for_test(&handle, primary_kind)
        .enqueue(primary)
        .unwrap();
    pause.wait_until_selected();

    assert!(offer_sidecar(&handle, sidecar).is_none());
    pause.release();

    let events = wait_for_fence_event(
        &handle,
        917,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 917),
    );
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.test_policy.primary == KmsTestOnlyPolicy::Required
                && ownership.job.test_policy.cursor == KmsTestOnlyPolicy::Skip
                && ownership.job.test_policy.effective() == KmsTestOnlyPolicy::Required
    )));
    let identity = events.iter().find_map(|event| {
        if let KmsWorkerEvent::Submitted { ownership } = event {
            Some(ownership.job.identity())
        } else {
            None
        }
    });
    handle
        .ack_pageflip_identity(identity.expect("submitted sidecar identity"), primary_id)
        .unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn qualified_sidecar_eliminates_superseded_cursor_test_requirement() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let (mut primary, primary_id, _) = two_owner_job(917);
    primary.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware;
    primary.cursor = KmsCursorUpdate::Set(AtomicCursorVisualState {
        visible: true,
        framebuffer_id: Some(917),
        ..AtomicCursorVisualState::hidden(64, 64)
    });
    primary.test_policy = KmsCommitTestPolicy::from_cursor(KmsTestOnlyPolicy::Required);
    let mut sidecar = test_sidecar(&primary, 9171, CursorSidecarCoupling::Independent);
    sidecar.revision =
        crate::native_output::presentation::plane::CursorRevision::initial().advance_motion();
    sidecar.assignment = crate::native_output::CursorPlaneAssignment::Atomic {
        desired_epoch: 2,
        state: Some(AtomicCursorVisualState {
            visible: true,
            framebuffer_id: Some(9171),
            ..AtomicCursorVisualState::hidden(64, 64)
        }),
    };
    sidecar.test_policy = KmsTestOnlyPolicy::Skip;
    sidecar.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware;
    let pause = handle.pause_collecting_sidecar_for_test();
    let primary_kind = primary.kind;
    reserve_for_test(&handle, primary_kind)
        .enqueue(primary)
        .unwrap();
    pause.wait_until_selected();

    assert!(offer_sidecar(&handle, sidecar).is_none());
    pause.release();

    let events = wait_for_fence_event(
        &handle,
        917,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 917),
    );
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.test_policy.primary == KmsTestOnlyPolicy::Skip
                && ownership.job.test_policy.cursor == KmsTestOnlyPolicy::Skip
                && ownership.job.test_policy.effective() == KmsTestOnlyPolicy::Skip
    )));
    {
        let requests = executor.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].test_only);
        assert!(matches!(&requests[0].cursor,
            KmsCursorUpdate::Set(state) if state.framebuffer_id == Some(9171)));
    }
    let identity = events.iter().find_map(|event| {
        if let KmsWorkerEvent::Submitted { ownership } = event {
            Some(ownership.job.identity())
        } else {
            None
        }
    });
    handle
        .ack_pageflip_identity(identity.expect("submitted sidecar identity"), primary_id)
        .unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn impossible_cursor_delivery_payloads_are_rejected() {
    let cursor_transaction = |job: &KmsCommitJob, desired| {
        crate::native_output::OutputTransaction::cursor_plane_delta(
            job.output_id,
            job.transaction_id,
            job.output_epoch.get(),
            oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(0),
            fixed_target(job),
            oblivion_one::native::scheduler::NativeOutputPacingMode::ReactiveDouble,
            job.token.get(),
            desired,
            crate::native_output::OutputReleasePlan::Pageflip,
        )
        .unwrap()
    };

    let mut disable_hardware = test_cursor_job(917);
    disable_hardware.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware;
    let disable_hardware_transaction = cursor_transaction(&disable_hardware, None);
    assert_eq!(
        disable_hardware.validate_against(&disable_hardware_transaction),
        Err(super::KmsCommitPayloadError::CursorDeliveryMismatch)
    );

    let mut disable_software = test_cursor_job(918);
    disable_software.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Software;
    let disable_software_transaction = cursor_transaction(&disable_software, None);
    assert_eq!(
        disable_software.validate_against(&disable_software_transaction),
        Err(super::KmsCommitPayloadError::CursorDeliveryMismatch)
    );

    let visible = AtomicCursorVisualState {
        visible: true,
        framebuffer_id: None,
        ..AtomicCursorVisualState::hidden(64, 64)
    };
    let mut visible_hidden = test_cursor_job(919);
    visible_hidden.cursor = KmsCursorUpdate::Set(visible.clone());
    visible_hidden.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden;
    let visible_hidden_transaction = cursor_transaction(&visible_hidden, Some(visible.clone()));
    assert_eq!(
        visible_hidden.validate_against(&visible_hidden_transaction),
        Err(super::KmsCommitPayloadError::CursorDeliveryMismatch)
    );

    let mut visible_software = test_cursor_job(920);
    visible_software.cursor = KmsCursorUpdate::Set(visible.clone());
    visible_software.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Software;
    let visible_software_transaction = cursor_transaction(&visible_software, Some(visible));
    assert_eq!(
        visible_software.validate_against(&visible_software_transaction),
        Err(super::KmsCommitPayloadError::CursorDeliveryMismatch)
    );
}

#[test]
fn software_primary_presentation_requires_a_matching_primary_payload() {
    let mut job = test_job(920);
    job.kind = crate::native_output::runtime::AtomicCommitKind::CompositedPrimary {
        transaction_id: job.transaction_id,
        frame_id: 920,
        framebuffer_id: 42,
    };
    job.primary = KmsPrimaryUpdate::Framebuffer {
        framebuffer: oblivion_one::native::kms::FramebufferId::new(42).unwrap(),
        in_fence: None,
        request_out_fence: true,
    };
    job.cursor_delivery =
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden;
    job.primary_cursor_presentation = KmsPrimaryCursorPresentation::Promote(
        crate::native_output::presentation::plane::PresentedCursorState {
            revision: crate::native_output::presentation::plane::CursorRevision::initial(),
            coupling: crate::native_output::presentation::plane::CursorCoupling::EmbeddedInPrimary,
            delivery: crate::native_output::presentation::plane::PresentedCursorDelivery::Software,
            framebuffer_id: None,
            image_generation: None,
            source: None,
            visible: false,
            output_position: crate::native_output::presentation::plane::CursorPlanePoint {
                x: 12,
                y: 34,
            },
            hotspot: crate::native_output::presentation::plane::CursorPlanePoint { x: 1, y: 2 },
        },
    );
    let transaction = crate::native_output::OutputTransaction::compatibility_composited(
        job.output_id,
        job.transaction_id,
        1,
        oblivion_one::native::presentation_deadline::MonotonicTimestampNs::new(0),
        fixed_target(&job),
        oblivion_one::native::scheduler::NativeOutputPacingMode::ReactiveDouble,
        920,
        1,
        42,
        None,
        oblivion_one::compositor::CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(920).unwrap(),
        ),
    )
    .unwrap();

    assert_eq!(
        job.validate_against(&transaction),
        Err(super::KmsCommitPayloadError::PrimaryCursorPresentationMismatch)
    );
}

#[test]
fn predecessor_pageflip_releases_latest_sidecar_with_queued_next_primary() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let first = test_job(340);
    let first_token = first.token;
    let first_transaction = first.transaction_id;
    reserve_for_test(&handle, first.kind)
        .enqueue(first)
        .unwrap();
    let first_events = wait_for_fence_event(&handle, 340, |event| {
        matches!(event, KmsWorkerEvent::Submitted { .. })
    });

    let mut second = test_job(341);
    second.validation_base = KmsValidationBase::Predecessor(
        first_events
            .iter()
            .find_map(|event| {
                if let KmsWorkerEvent::Submitted { ownership } = event {
                    Some(ownership.job.identity())
                } else {
                    None
                }
            })
            .expect("submitted predecessor identity"),
    );
    let second_token = second.token;
    let second_transaction = second.transaction_id;
    let older = test_sidecar(&second, 909, CursorSidecarCoupling::Independent);
    let latest = test_sidecar(&second, 910, CursorSidecarCoupling::Independent);
    let latest_id = latest.id;
    reserve_for_test(&handle, second.kind)
        .enqueue(second)
        .unwrap();
    offer_sidecar(&handle, older);
    assert!(offer_sidecar(&handle, latest).is_some());
    handle
        .ack_pageflip(first_token, first_transaction, 1)
        .unwrap();

    let second_events = wait_for_fence_event(
        &handle,
        341,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token == second_token),
    );
    assert!(second_events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.token == second_token
                && ownership.job.owners.cursor().and_then(|owner| owner.sidecar_id)
                    == Some(latest_id)
    )));
    handle
        .ack_pageflip(second_token, second_transaction, 1)
        .unwrap();
    drop(first_events);
    drop(second_events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn sidecar_offered_after_freeze_remains_pending() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let job = test_job(334);
    let token = job.token;
    let transaction_id = job.transaction_id;
    let pause = handle.pause_after_freeze_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    pause.wait_until_selected();
    let sidecar = test_sidecar(&test_job(334), 901, CursorSidecarCoupling::Independent);
    let sidecar_id = sidecar.id;
    assert!(offer_sidecar(&handle, sidecar).is_none());
    pause.release();

    let events = wait_for_fence_event(&handle, 334, |event| {
        matches!(event, KmsWorkerEvent::Submitted { .. })
    });
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if matches!(ownership.job.cursor, KmsCursorUpdate::Unchanged)
    )));
    assert_eq!(handle.pending_cursor_sidecar_id(), Some(sidecar_id));
    handle.ack_pageflip(token, transaction_id, 1).unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn coupled_sidecar_offered_after_freeze_is_returned_when_primary_completes() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let (job, primary_id, _) = two_owner_job(342);
    let token = job.token;
    let pause = handle.pause_after_freeze_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    pause.wait_until_selected();

    let sidecar = test_sidecar(
        &test_job(342),
        911,
        CursorSidecarCoupling::MustBundleWith(primary_id),
    );
    let sidecar_id = sidecar.id;
    assert!(offer_sidecar(&handle, sidecar).is_none());
    pause.release();

    let submitted = wait_for_fence_event(&handle, 342, |event| {
        matches!(event, KmsWorkerEvent::Submitted { .. })
    });
    assert!(submitted
        .iter()
        .any(|event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token == token)));
    handle.ack_pageflip(token, primary_id, 1).unwrap();
    let returned = wait_for_fence_event(&handle, 342, |event| {
        matches!(event, KmsWorkerEvent::CursorSidecarReturned { .. })
    });
    assert!(returned.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::CursorSidecarReturned { sidecar, .. } if sidecar.id == sidecar_id
    )));
    assert!(handle.pending_cursor_sidecar_id().is_none());

    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn older_cursor_sidecar_cannot_evict_newer_revision_in_same_domain() {
    let job = test_job(335);
    let older = test_sidecar(&job, 902, CursorSidecarCoupling::Independent);
    let mut newer = test_sidecar(&job, 903, CursorSidecarCoupling::Independent);
    newer.revision = newer.revision.advance_motion();
    let shared = Arc::new(super::queue::WorkerShared::new(super::queue::create_eventfd().unwrap()));
    assert!(shared.offer_cursor_sidecar(newer.clone()).unwrap().is_none());
    let rejected = shared.offer_cursor_sidecar(older).unwrap_err();
    assert_eq!(rejected.reason, super::KmsWorkerAdmissionError::DuplicateCandidate);
    assert_eq!(shared.state.lock().unwrap().cursor_sidecar.pending().unwrap().id, newer.id);
    let other = test_sidecar(&job, 904, CursorSidecarCoupling::MustBundleWith(job.transaction_id));
    assert!(!newer.supersedes(&other));
}

#[test]
fn bounded_coalescing_preserves_revision_across_retarget_and_incomparable_updates() {
    let job = test_job(335);
    let mut latest = test_sidecar(&job, 911, CursorSidecarCoupling::Independent);
    latest.revision = latest.revision.advance_motion().advance_visibility();
    let shared = Arc::new(super::queue::WorkerShared::new(super::queue::create_eventfd().unwrap()));
    assert!(shared.offer_cursor_sidecar(latest.clone()).unwrap().is_none());
    let mut stale = test_sidecar(&test_job(336), 912, CursorSidecarCoupling::Independent);
    stale.revision = stale.revision.advance_motion();
    assert_eq!(shared.offer_cursor_sidecar(stale).unwrap_err().reason, super::KmsWorkerAdmissionError::DuplicateCandidate);
    let mut incomparable = test_sidecar(&job, 913, CursorSidecarCoupling::Independent);
    incomparable.revision = incomparable.revision.advance_image();
    assert_eq!(shared.offer_cursor_sidecar(incomparable).unwrap_err().reason, super::KmsWorkerAdmissionError::DuplicateCandidate);
    assert_eq!(shared.state.lock().unwrap().cursor_sidecar.pending().unwrap().id, latest.id);
    let mut incoming = test_sidecar(&job, 914, CursorSidecarCoupling::Independent);
    incoming.revision = latest.revision.advance_motion();
    let expected = incoming.id;
    assert_eq!(shared.offer_cursor_sidecar(incoming).unwrap().unwrap().id, latest.id);
    let metrics = shared.metrics.snapshot();
    assert_eq!(metrics.cursor_coalescing_stale, 2);
    assert_eq!(metrics.cursor_coalescing_compatible, 1);
    assert_eq!(shared.state.lock().unwrap().cursor_sidecar.pending().unwrap().id, expected);
}

#[test]
fn exact_unleased_duplicate_retains_owner_without_false_replacement() {
    let job = test_job(335);
    let first = test_sidecar(&job, 915, CursorSidecarCoupling::Independent);
    let shared = Arc::new(super::queue::WorkerShared::new(super::queue::create_eventfd().unwrap()));
    assert!(shared.offer_cursor_sidecar(first.clone()).unwrap().is_none());
    let mut duplicate = test_sidecar(&job, 916, CursorSidecarCoupling::Independent);
    duplicate.assignment = first.assignment.clone();
    assert_eq!(shared.offer_cursor_sidecar(duplicate).unwrap_err().reason, super::KmsWorkerAdmissionError::DuplicateCandidate);
    assert_eq!(shared.metrics.snapshot().cursor_coalescing_duplicates, 1);
    assert_eq!(shared.metrics.snapshot().cursor_sidecars_replaced, 0);
    assert_eq!(shared.state.lock().unwrap().cursor_sidecar.pending().unwrap().id, first.id);
    // A new validation requirement must not be suppressed as redundant.
    let mut required = first.clone();
    required.test_policy = KmsTestOnlyPolicy::Required;
    assert!(shared.offer_cursor_sidecar(required).unwrap().is_some());
}

#[test]
fn independent_fusion_test_rejection_revalidates_and_submits_original_primary() {
    let executor = Arc::new(RecordingExecutor::accepting());
    *executor.test_outcomes.lock().unwrap() = VecDeque::from([
        Err(oblivion_one::native::kms::AtomicKmsErrorKind::TestOnlyRejected),
        Ok(()),
    ]);
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let job = test_job(335);
    let identity = job.identity();
    let transaction = job.transaction_id;
    let token = job.token;
    let mut sidecar = test_sidecar(&job, 902, CursorSidecarCoupling::Independent);
    sidecar.test_policy = KmsTestOnlyPolicy::Required;
    let sidecar_id = sidecar.id;
    let pause = handle.pause_collecting_sidecar_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    pause.wait_until_selected();
    assert!(offer_sidecar(&handle, sidecar).is_none());
    pause.release();
    let events = wait_for_fence_event(&handle, 335, |event| matches!(event, KmsWorkerEvent::Submitted { .. }));
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::CursorSidecarReturned { sidecar, .. } if sidecar.id == sidecar_id)));
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.identity() == identity && ownership.job.cursor == KmsCursorUpdate::Unchanged)));
    let requests = executor.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(handle.metrics_snapshot().cursor_fusion_test_fallbacks, 1);
    assert_eq!(handle.metrics_snapshot().cursor_fusion_submitted, 0);
    assert!(requests[0].test_only && requests[0].cursor == KmsCursorUpdate::Disable);
    assert!(requests[1].test_only && requests[1].cursor == KmsCursorUpdate::Unchanged);
    assert!(!requests[2].test_only && requests[2].cursor == KmsCursorUpdate::Unchanged);
    drop(requests);
    handle.ack_pageflip_identity(identity, transaction).unwrap();
    assert_eq!(token, identity.token);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn rejected_multi_overlay_configuration_falls_back_to_composited_primary() {
    use crate::native_output::scanout::{OverlayPlaneLease, KmsBufferOwners, test_direct_primary_framebuffer};
    use oblivion_one::native::kms::{AtomicKmsErrorKind, AtomicOverlayUpdate, AtomicPlaneGeometry, FramebufferId};
    let executor = Arc::new(RecordingExecutor::accepting());
    *executor.test_outcomes.lock().unwrap() = VecDeque::from([Err(AtomicKmsErrorKind::TestOnlyRejected), Ok(())]);
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let mut job = test_job(335);
    job.kind = crate::native_output::runtime::AtomicCommitKind::CompositedPrimary {
        transaction_id: job.transaction_id,
        frame_id: 335,
        framebuffer_id: 42,
    };
    let identity = job.identity();
    let transaction = job.transaction_id;
    let geometry = AtomicPlaneGeometry::fullscreen(640, 360).unwrap();
    let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (fb, buffer, cleanup) = test_direct_primary_framebuffer(70);
    let attachment = super::KmsOverlayUpdate::Attach {
        framebuffer: FramebufferId::new(70).unwrap(),
        geometry,
        lease: OverlayPlaneLease::new(8, 1, geometry, buffer, fb, live.clone(), &KmsBufferOwners::default()),
    };
    job.overlay = super::KmsOverlayUpdate::try_batch(vec![attachment, super::KmsOverlayUpdate::Detach { plane_id: 9 }]).unwrap();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(&handle, 335, |event| matches!(event, KmsWorkerEvent::Submitted { .. }));
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::Submitted { ownership }
        if ownership.job.overlay.kms_updates().unwrap().iter().all(|update| matches!(update, AtomicOverlayUpdate::Detach { .. })))));
    assert_eq!(cleanup.load(std::sync::atomic::Ordering::Acquire), 1);
    assert_eq!(live.load(std::sync::atomic::Ordering::Acquire), 0);
    let requests = executor.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].test_only && requests[1].test_only && !requests[2].test_only);
    drop(requests);
    handle.ack_pageflip_identity(identity, transaction).unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn single_overlay_rejection_retests_complete_primary_and_releases_optional_lease() {
    use crate::native_output::scanout::{OverlayPlaneLease, KmsBufferOwners, test_direct_primary_framebuffer};
    use oblivion_one::native::kms::{AtomicKmsErrorKind, AtomicOverlayUpdate, AtomicPlaneGeometry, FramebufferId};
    let executor = Arc::new(RecordingExecutor::accepting());
    *executor.test_outcomes.lock().unwrap() = VecDeque::from([Err(AtomicKmsErrorKind::TestOnlyRejected), Ok(())]);
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let mut job = test_job(337);
    job.kind = crate::native_output::runtime::AtomicCommitKind::CompositedPrimary {
        transaction_id: job.transaction_id, frame_id: 337, framebuffer_id: 42,
    };
    let identity = job.identity();
    let transaction = job.transaction_id;
    let token = job.token;
    let geometry = AtomicPlaneGeometry::fullscreen(640, 360).unwrap();
    let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (fb, buffer, cleanup) = test_direct_primary_framebuffer(70);
    job.overlay = super::KmsOverlayUpdate::Attach {
        framebuffer: FramebufferId::new(70).unwrap(), geometry,
        lease: OverlayPlaneLease::new(8, 1, geometry, buffer, fb, live.clone(), &KmsBufferOwners::default()),
    };
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(&handle, token.get(), |event| matches!(event, KmsWorkerEvent::Submitted { .. }));
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::Submitted { ownership }
        if matches!(ownership.job.overlay.kms_update(), Some(AtomicOverlayUpdate::Detach { .. })))));
    assert_eq!(cleanup.load(std::sync::atomic::Ordering::Acquire), 1);
    assert_eq!(live.load(std::sync::atomic::Ordering::Acquire), 0);
    let requests = executor.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].test_only && requests[1].test_only && !requests[2].test_only);
    drop(requests);
    handle.ack_pageflip_identity(identity, transaction).unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn combined_overlay_batch_requires_full_test_before_submission() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let mut job = test_job(335);
    let identity = job.identity();
    let transaction = job.transaction_id;
    job.overlay = super::KmsOverlayUpdate::try_batch(vec![
        super::KmsOverlayUpdate::Detach { plane_id: 8 },
        super::KmsOverlayUpdate::Detach { plane_id: 9 },
    ]).unwrap();
    assert_eq!(job.test_policy.effective(), KmsTestOnlyPolicy::Skip);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(&handle, 335, |event| matches!(event, KmsWorkerEvent::Submitted { .. }));
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::Submitted { ownership }
        if ownership.job.overlay.kms_updates().unwrap().len() == 2
        && ownership.job.test_only_duration_ns.is_some())));
    let requests = executor.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].test_only);
    assert!(!requests[1].test_only);
    drop(requests);
    handle.ack_pageflip_identity(identity, transaction).unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn plane_fusion_refuses_conflicting_crtc_properties() {
    let job = test_job(335);
    let mut sidecar = test_sidecar(&job, 902, CursorSidecarCoupling::Independent);
    assert!(sidecar.can_fuse_with(&job));
    sidecar.transaction = Arc::new(
        (*sidecar.transaction).clone().with_presentation_state(
            oblivion_one::compositor::OutputPresentationMode::Vsync,
            oblivion_one::compositor::DrmContentType::Game,
        ).unwrap()
    );
    assert!(!sidecar.can_fuse_with(&job));
}

#[test]
fn plane_fusion_does_not_claim_sidecar_from_another_crtc() {
    let job = test_job(335);
    let mut sidecar = test_sidecar(&job, 902, CursorSidecarCoupling::Independent);
    sidecar.crtc_id += 1;
    assert!(!sidecar.can_fuse_with(&job));
}

#[test]
fn sidecar_mailbox_replaces_exactly_once_and_never_exceeds_one() {
    let job = test_job(335);
    let first = test_sidecar(&job, 902, CursorSidecarCoupling::Independent);
    let first_id = first.id;
    let second = test_sidecar(&job, 903, CursorSidecarCoupling::Independent);
    let second_id = second.id;
    let mut mailbox = CursorSidecarMailbox::default();

    assert!(mailbox.offer(first).is_none());
    let replaced = mailbox.offer(second).unwrap();
    assert_eq!(replaced.id, first_id);
    assert_eq!(mailbox.len(), 1);
    assert_eq!(mailbox.pending().map(|sidecar| sidecar.id), Some(second_id));
}

#[test]
fn motion_replacement_does_not_copy_existing_required_primary_coupling() {
    let job = test_job(338);
    let required = job.transaction_id;
    let coupled = test_sidecar(&job, 906, CursorSidecarCoupling::MustBundleWith(required));
    let motion = test_sidecar(&job, 907, CursorSidecarCoupling::Independent);
    let mut mailbox = CursorSidecarMailbox::default();
    mailbox.offer(coupled);

    let replaced = mailbox.offer(motion).unwrap();
    assert_eq!(
        replaced.coupling,
        CursorSidecarCoupling::MustBundleWith(required)
    );
    assert_eq!(
        mailbox.pending().map(|sidecar| sidecar.coupling),
        Some(CursorSidecarCoupling::Independent)
    );
}

#[test]
fn cross_output_sidecar_is_neither_claimed_nor_promoted() {
    let job = test_job(336);
    let sidecar = test_sidecar(&job, 901, CursorSidecarCoupling::Independent);
    let id = sidecar.id;
    let other_output = oblivion_one::core::OutputId::from_raw(2).unwrap();
    let mut mailbox = CursorSidecarMailbox::default();
    mailbox.offer(sidecar);
    assert!(mailbox.claim_for(other_output, job.output_epoch.get(), job.crtc_id, fixed_target(&job), None).is_none());
    assert!(mailbox.take_independent_due(other_output, job.output_epoch.get(), job.crtc_id, fixed_target(&job)).is_none());
    assert_eq!(mailbox.pending().map(|sidecar| sidecar.id), Some(id));
}

#[test]
fn mismatched_generation_crtc_and_primary_do_not_consume_sidecar() {
    let job = test_job(336);
    let required = job.transaction_id;
    let sidecar = test_sidecar(&job, 904, CursorSidecarCoupling::MustBundleWith(required));
    let id = sidecar.id;
    let mut mailbox = CursorSidecarMailbox::default();
    mailbox.offer(sidecar);

    assert!(
        mailbox
            .claim_for(
                job.output_id,
                job.output_epoch.get() + 1,
                job.crtc_id,
                fixed_target(&job),
                Some(required),
            )
            .is_none()
    );
    assert!(
        mailbox
            .claim_for(
                job.output_id,
                job.output_epoch.get(),
                job.crtc_id + 1,
                fixed_target(&job),
                Some(required),
            )
            .is_none()
    );
    assert!(
        mailbox
            .claim_for(
                job.output_id,
                job.output_epoch.get(),
                job.crtc_id,
                fixed_target(&job),
                Some(crate::native_output::OutputTransactionId::new(
                    std::num::NonZeroU64::new(999).unwrap()
                ))
            )
            .is_none()
    );
    assert_eq!(mailbox.pending().map(|sidecar| sidecar.id), Some(id));
    assert_eq!(
        mailbox
            .claim_for(
                job.output_id,
                job.output_epoch.get(),
                job.crtc_id,
                fixed_target(&job),
                Some(required),
            )
            .map(|sidecar| sidecar.id),
        Some(id)
    );
    assert_eq!(mailbox.len(), 0);
}

#[test]
fn quiesce_returns_pending_sidecar_owner() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let sidecar = test_sidecar(&test_job(337), 905, CursorSidecarCoupling::Independent);
    let id = sidecar.id;
    offer_sidecar(&handle, sidecar);
    handle.request_quiesce();
    let events = wait_for_fence_event(&handle, 337, |event| {
        matches!(event, KmsWorkerEvent::Quiesced { .. })
    });
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Quiesced {
            returned_sidecar: Some(sidecar),
            ..
        } if sidecar.id == id
    )));
    handle.join().unwrap();
}

#[test]
fn shutdown_snapshot_returns_pending_sidecar_owner() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let sidecar = test_sidecar(&test_job(342), 911, CursorSidecarCoupling::Independent);
    let id = sidecar.id;
    offer_sidecar(&handle, sidecar);

    let snapshot = handle.begin_shutdown_quiesce().unwrap();
    assert_eq!(snapshot.pending_sidecar.map(|sidecar| sidecar.id), Some(id));
    handle.join().unwrap();
}

#[test]
fn independent_sidecar_stays_available_for_matching_primary_before_freeze() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let (primary, primary_id, _) = two_owner_job(920);
    let target = fixed_target(&primary);
    let crtc = primary.crtc_id;
    let generation = primary.output_epoch.get();
    let mut sidecar = test_sidecar(&primary, 9201, CursorSidecarCoupling::Independent);
    sidecar.revision =
        crate::native_output::presentation::plane::CursorRevision::initial().advance_motion();
    let sidecar_id = sidecar.id;
    let pause = handle.pause_collecting_sidecar_for_test();
    reserve_for_test(&handle, primary.kind)
        .enqueue(primary)
        .unwrap();
    pause.wait_until_selected();
    assert!(offer_sidecar(&handle, sidecar).is_none());
    assert!(
        handle
            .take_due_independent_cursor_sidecar(oblivion_one::core::OutputId::from_raw(1).unwrap(), generation, crtc, target)
            .is_none()
    );
    assert_eq!(handle.pending_cursor_sidecar_id(), Some(sidecar_id));
    pause.release();
    let events = wait_for_fence_event(&handle, 920, |event| {
        matches!(event,
        KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 920)
    });
    let identity = events
        .iter()
        .find_map(|event| match event {
            KmsWorkerEvent::Submitted { ownership } => {
                assert_eq!(
                    ownership
                        .job
                        .owners
                        .cursor()
                        .and_then(|owner| owner.sidecar_id),
                    Some(sidecar_id)
                );
                Some(ownership.job.identity())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        handle.metrics_snapshot().cursor_sidecar_promotion_deferrals,
        1
    );
    assert_eq!(handle.metrics_snapshot().cursor_sidecars_claimed, 1);
    assert_eq!(handle.metrics_snapshot().cursor_sidecars_promoted, 0);
    assert_eq!(
        executor
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| !r.test_only)
            .count(),
        1
    );
    handle.ack_pageflip_identity(identity, primary_id).unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn obsolete_sidecar_is_settled_by_freeze_without_counting_as_merge() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let (primary, primary_id, _) = two_owner_job(921);
    let target = fixed_target(&primary);
    let crtc = primary.crtc_id;
    let generation = primary.output_epoch.get();
    let sidecar = test_sidecar(&primary, 9211, CursorSidecarCoupling::Independent);
    let sidecar_id = sidecar.id;
    let pause = handle.pause_collecting_sidecar_for_test();
    reserve_for_test(&handle, primary.kind)
        .enqueue(primary)
        .unwrap();
    pause.wait_until_selected();
    assert!(offer_sidecar(&handle, sidecar).is_none());
    assert!(
        handle
            .take_due_independent_cursor_sidecar(oblivion_one::core::OutputId::from_raw(1).unwrap(), generation, crtc, target)
            .is_none()
    );
    assert_eq!(handle.pending_cursor_sidecar_id(), Some(sidecar_id));
    pause.release();
    let events = wait_for_fence_event(&handle, 921, |event| {
        matches!(event,
        KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 921)
    });
    let identity = events
        .iter()
        .find_map(|event| match event {
            KmsWorkerEvent::Submitted { ownership } => {
                assert_eq!(
                    ownership
                        .job
                        .owners
                        .cursor()
                        .and_then(|owner| owner.sidecar_id),
                    None
                );
                Some(ownership.job.identity())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        handle.metrics_snapshot().cursor_sidecar_promotion_deferrals,
        0
    );
    assert_eq!(handle.metrics_snapshot().cursor_sidecars_claimed, 0);
    assert_eq!(handle.metrics_snapshot().cursor_fusion_blockers[super::cursor_sidecar::CursorFusionBlocker::StaleRevision as usize], 1);
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::CursorSidecarReturned { sidecar, .. } if sidecar.id == sidecar_id)));
    assert_eq!(handle.metrics_snapshot().cursor_sidecars_promoted, 0);
    assert_eq!(
        executor
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| !r.test_only)
            .count(),
        1
    );
    handle.ack_pageflip_identity(identity, primary_id).unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn independent_sidecar_promotes_at_deadline_but_coupled_sidecar_never_does() {
    let job = test_job(343);
    let independent = test_sidecar(&job, 912, CursorSidecarCoupling::Independent);
    let independent_id = independent.id;
    let mut mailbox = CursorSidecarMailbox::default();
    mailbox.offer(independent);
    assert_eq!(
        mailbox
            .take_independent_due(job.output_id, job.output_epoch.get(), job.crtc_id, fixed_target(&job))
            .map(|sidecar| sidecar.id),
        Some(independent_id)
    );

    let coupled = test_sidecar(
        &job,
        913,
        CursorSidecarCoupling::MustBundleWith(job.transaction_id),
    );
    let coupled_id = coupled.id;
    mailbox.offer(coupled);
    assert!(
        mailbox
            .take_independent_due(job.output_id, job.output_epoch.get(), job.crtc_id, fixed_target(&job))
            .is_none()
    );
    assert_eq!(
        mailbox.pending().map(|sidecar| sidecar.id),
        Some(coupled_id)
    );
}

fn required_direct_test_job(token: u64) -> KmsCommitJob {
    let mut job = test_job(token);
    job.test_policy.primary = KmsTestOnlyPolicy::Required;
    job.cursor = KmsCursorUpdate::Set(AtomicCursorVisualState {
        framebuffer_id: Some(91),
        visible: true,
        ..AtomicCursorVisualState::hidden(64, 64)
    });
    job.primary = KmsPrimaryUpdate::Framebuffer {
        framebuffer: oblivion_one::native::kms::FramebufferId::new(42).unwrap(),
        in_fence: None,
        request_out_fence: true,
    };
    job
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedAtomicRequest {
    framebuffer_id: u32,
    cursor: KmsCursorUpdate,
    test_only: bool,
    request_out_fence: bool,
}

#[derive(Debug)]
struct RecordingExecutor {
    test_outcomes: Mutex<VecDeque<Result<(), oblivion_one::native::kms::AtomicKmsErrorKind>>>,
    submit_outcomes: Mutex<VecDeque<Result<(), oblivion_one::native::kms::AtomicKmsErrorKind>>>,
    requests: Mutex<Vec<RecordedAtomicRequest>>,
    real_input_fence_fds: Mutex<Vec<i32>>,
    real_input_fence_open: Mutex<Vec<bool>>,
}

impl RecordingExecutor {
    fn accepting() -> Self {
        Self {
            test_outcomes: Mutex::new(VecDeque::from([Ok(())])),
            submit_outcomes: Mutex::new(VecDeque::from([Ok(())])),
            requests: Mutex::new(Vec::new()),
            real_input_fence_fds: Mutex::new(Vec::new()),
            real_input_fence_open: Mutex::new(Vec::new()),
        }
    }

    fn record(&self, job: &KmsCommitJob, test_only: bool) {
        let (framebuffer_id, request_out_fence) = match &job.primary {
            KmsPrimaryUpdate::Framebuffer {
                framebuffer,
                request_out_fence,
                ..
            } => (framebuffer.get(), *request_out_fence),
            KmsPrimaryUpdate::Unchanged => (0, false),
        };
        self.requests.lock().unwrap().push(RecordedAtomicRequest {
            framebuffer_id,
            cursor: job.cursor.clone(),
            test_only,
            request_out_fence: !test_only && request_out_fence,
        });
    }

    fn next_outcome(
        outcomes: &Mutex<VecDeque<Result<(), oblivion_one::native::kms::AtomicKmsErrorKind>>>,
    ) -> Result<(), KmsWorkerSubmitFailure> {
        match outcomes.lock().unwrap().pop_front().unwrap_or(Ok(())) {
            Ok(()) => Ok(()),
            Err(kind) => Err(KmsWorkerSubmitFailure::new(kind, "fake Atomic ioctl")),
        }
    }
}

impl KmsCommitExecutor for RecordingExecutor {
    fn test_with_prepared_overlays(
        &self, job: &KmsCommitJob, overlays: &[oblivion_one::native::kms::AtomicOverlayUpdate],
    ) -> Result<(), KmsWorkerSubmitFailure> {
        assert_eq!(overlays, job.overlay.kms_updates().unwrap().as_slice());
        self.test_only(job)
    }

    fn submit_with_prepared_overlays(
        &self, job: &KmsCommitJob,
        overlays: &[oblivion_one::native::kms::AtomicOverlayUpdate],
        _deltas_enabled: bool,
        _confirmed: Option<(oblivion_one::compositor::OutputPresentationMode, oblivion_one::compositor::DrmContentType)>,
        _confirmed_overlays: &[oblivion_one::native::kms::AtomicOverlayUpdate],
        _confirmed_geometry: Option<oblivion_one::native::kms::AtomicPlaneGeometry>,
        _confirmed_cursor: Option<oblivion_one::native::kms::AtomicCursorVisualState>,
    ) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        assert_eq!(overlays, job.overlay.kms_updates().unwrap().as_slice());
        self.submit(job)
    }

    fn test_only(&self, job: &KmsCommitJob) -> Result<(), KmsWorkerSubmitFailure> {
        self.record(job, true);
        Self::next_outcome(&self.test_outcomes)
    }

    fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        self.record(job, false);
        let input_fence_fd = match &job.primary {
            KmsPrimaryUpdate::Framebuffer { in_fence, .. } => {
                in_fence.as_ref().map(AsRawFd::as_raw_fd)
            }
            KmsPrimaryUpdate::Unchanged => None,
        };
        self.real_input_fence_fds
            .lock()
            .unwrap()
            .push(input_fence_fd.unwrap_or(-1));
        self.real_input_fence_open
            .lock()
            .unwrap()
            .push(input_fence_fd.is_some_and(|fd| !fd_is_closed(fd)));
        Self::next_outcome(&self.submit_outcomes)?;
        Ok(KmsWorkerSubmission {
            out_fence: None,
            omitted_properties: 0,
        })
    }
}

#[test]
fn direct_worker_tests_then_submits_the_same_primary_and_cursor_state() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let job = required_direct_test_job(34);
    let token = job.token;
    let transaction_id = job.transaction_id;
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();

    let events = wait_for_fence_event(
        &handle,
        34,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 34),
    );
    let requests = executor.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].test_only);
    assert!(!requests[1].test_only);
    assert_eq!(requests[0].framebuffer_id, requests[1].framebuffer_id);
    assert_eq!(requests[0].cursor, requests[1].cursor);
    assert!(!requests[0].request_out_fence);
    assert!(requests[1].request_out_fence);
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::Submitted { ownership }
            if ownership.job.test_only_duration_ns.is_some()
    )));

    handle.ack_pageflip(token, transaction_id, 1).unwrap();
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn direct_test_rejection_prevents_real_submit() {
    let executor = Arc::new(RecordingExecutor {
        test_outcomes: Mutex::new(VecDeque::from([Err(
            oblivion_one::native::kms::AtomicKmsErrorKind::TestOnlyRejected,
        )])),
        submit_outcomes: Mutex::new(VecDeque::from([Ok(())])),
        requests: Mutex::new(Vec::new()),
        real_input_fence_fds: Mutex::new(Vec::new()),
        real_input_fence_open: Mutex::new(Vec::new()),
    });
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let job = required_direct_test_job(35);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();

    let events = wait_for_fence_event(
        &handle,
        35,
        |event| matches!(event, KmsWorkerEvent::TestRejected { job, .. } if job.token.get() == 35),
    );
    let requests = executor.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].test_only);
    assert!(events.iter().any(|event| {
        matches!(event, KmsWorkerEvent::TestRejected { job, .. } if job.token.get() == 35)
    }));
    assert!(events.iter().any(|event| matches!(
        event,
        KmsWorkerEvent::TestRejected { job, .. }
            if job.test_only_duration_ns.is_some()
    )));

    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn direct_test_only_does_not_consume_input_fence() {
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let fence = test_input_fence();
    let raw_fd = fence.as_raw_fd();
    let original_identity = fd_identity(raw_fd);
    let mut job = required_direct_test_job(36);
    job.primary = KmsPrimaryUpdate::Framebuffer {
        framebuffer: oblivion_one::native::kms::FramebufferId::new(42).unwrap(),
        in_fence: Some(fence),
        request_out_fence: true,
    };
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();

    let events = wait_for_fence_event(
        &handle,
        36,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 36),
    );
    assert_eq!(*executor.real_input_fence_fds.lock().unwrap(), vec![raw_fd]);
    assert_eq!(*executor.real_input_fence_open.lock().unwrap(), vec![true]);
    assert_eq!(executor.requests.lock().unwrap().len(), 2);

    handle
        .ack_pageflip(test_job(36).token, test_job(36).transaction_id, 1)
        .unwrap();
    drop(events);
    for _ in 0..100 {
        if fd_is_closed_or_reused(raw_fd, original_identity.as_deref()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(fd_is_closed_or_reused(raw_fd, original_identity.as_deref()));
    handle.request_quiesce();
    handle.join().unwrap();
}

fn overlay_retirement_job() -> (KmsCommitJob, crate::native_output::OutputTransaction) {
    use crate::native_output::presentation::{pipeline::PresentedPrimaryState, plane::{PresentedPlaneSnapshot, PlanePageflipIdentity}, transaction::FramePresentationReservation};
    use crate::native_output::runtime::AtomicCommitKind;
    use oblivion_one::native::{kms::PageFlipToken, presentation_deadline::PresentationTargetReason};
    let mut job = test_job(7001);
    let primary_token = PageFlipToken::new(7000).unwrap();
    let mut target = fixed_target(&job);
    target.reason = PresentationTargetReason::Normal;
    target.estimated = false;
    target.selection_evidence.binding = true;
    job.reservation = FramePresentationReservation::Fixed(target);
    let snapshot = PresentedPlaneSnapshot::legacy(Some(PresentedPrimaryState::Composed {
        transaction_id: test_job(7000).transaction_id,
        token: primary_token,
        pageflip: PlanePageflipIdentity::from_pageflip(primary_token, job.output_epoch.get(), job.crtc_id),
        slot: crate::native_output::scanout::OutputSlotId::new(0).unwrap(),
        framebuffer_id: 42,
        pool_generation: 1,
        presentation_serial: 1,
    }));
    job.validation_base = KmsValidationBase::Presented { snapshot, output_id: job.output_id, output_generation: job.output_epoch.get(), crtc_id: job.crtc_id };
    let descriptor = crate::native_output::OutputTransaction::overlay_retirement(
        job.output_id, job.transaction_id, job.output_epoch.get(), job.queued_at, target,
        primary_token, snapshot.revision, vec![8, 9], oblivion_one::compositor::DrmContentType::Graphics,
    ).unwrap();
    job.kind = AtomicCommitKind::OverlayDelta { transaction_id: job.transaction_id };
    job.owners = KmsBundleOwners::for_transaction(job.kind, Arc::new(descriptor.clone()), None, None).unwrap();
    job.primary = KmsPrimaryUpdate::Unchanged;
    job.overlay = super::KmsOverlayUpdate::try_batch(vec![super::KmsOverlayUpdate::Detach { plane_id: 8 }, super::KmsOverlayUpdate::Detach { plane_id: 9 }]).unwrap();
    job.test_policy.primary = KmsTestOnlyPolicy::Required;
    (job, descriptor)
}

#[test]
fn overlay_refresh_owns_frame_batch_and_submits_only_exact_attachment() {
    use crate::native_output::presentation::transaction::OverlayPlaneAssignment;
    use crate::native_output::scanout::{OverlayPlaneLease,KmsBufferOwners,test_direct_primary_framebuffer};
    use oblivion_one::native::kms::{AtomicPlaneGeometry,FramebufferId,AtomicOverlayUpdate};
    let (mut job,_) = overlay_retirement_job();
    let KmsValidationBase::Presented {snapshot,..} = job.validation_base else { unreachable!() };
    let primary_token = snapshot.primary.unwrap().pageflip_identity().token;
    let geometry = AtomicPlaneGeometry::window_at(10,10,20,20).unwrap();
    let (fb,buffer,cleanup) = test_direct_primary_framebuffer(70);
    let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let lease = OverlayPlaneLease::new(8,1,geometry,buffer,fb,live.clone(),&KmsBufferOwners::default()).with_refresh_primary(primary_token);
    let batch = oblivion_one::compositor::CompositorFrameBatchId::new(std::num::NonZeroU64::new(1).unwrap());
    let descriptor = crate::native_output::OutputTransaction::overlay_refresh(
        job.output_id,job.transaction_id,job.output_epoch.get(),job.queued_at,fixed_target(&job),
        primary_token,snapshot.revision,10,vec![OverlayPlaneAssignment{plane_id:8,framebuffer_id:70,geometry}],
        batch,oblivion_one::compositor::DrmContentType::Graphics).unwrap();
    job.owners = KmsBundleOwners::for_transaction(job.kind,Arc::new(descriptor.clone()),None,None).unwrap();
    job.overlay = super::KmsOverlayUpdate::Attach {framebuffer:FramebufferId::new(70).unwrap(),geometry,lease};
    assert!(job.validate_against(&descriptor).is_ok());
    let attachment = std::mem::replace(&mut job.overlay,super::KmsOverlayUpdate::Detach{plane_id:8});
    assert!(job.validate_executable_contract().is_err());
    job.overlay = attachment;
    let identity = job.identity();
    let tx = job.transaction_id;
    let token = job.token;
    let mut ledger = crate::native_output::presentation::ledger::OutputTransactionLedger::new();
    ledger.insert(descriptor.clone()).unwrap();
    ledger.mark_queued(tx,job.output_epoch.get(),job.queued_at).unwrap();
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    reserve_for_test(&handle,job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(&handle,token.get(),|event| matches!(event,KmsWorkerEvent::Submitted{..}));
    let ownership = events.iter().find_map(|event|match event {KmsWorkerEvent::Submitted{ownership}=>Some(ownership),_=>None}).unwrap();
    assert!(ownership.job.validate_submitted_against(&descriptor).is_ok());
    assert!(matches!(ownership.job.overlay.kms_update(),Some(AtomicOverlayUpdate::Attach{..})));
    ledger.mark_submitted(tx,token,ownership.submit_returned_at).unwrap();
    assert_eq!(executor.requests.lock().unwrap().len(),2);
    handle.ack_pageflip_identity(identity,tx).unwrap();
    let accepted = ledger.accept_presented(tx,token,identity.output_generation,ownership.submit_returned_at,Some(7001)).unwrap();
    assert_eq!(accepted.obligations().frame_batch_id(),Some(batch));
    ledger.finalize_terminal(accepted).unwrap();
    assert_eq!(live.load(std::sync::atomic::Ordering::Acquire),1);
    drop(events);
    assert_eq!(cleanup.load(std::sync::atomic::Ordering::Acquire),1);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn overlay_retirement_requires_exact_proof_and_plane_set() {
    let (mut job, descriptor) = overlay_retirement_job();
    assert!(job.validate_against(&descriptor).is_ok());
    assert_eq!(job.identity().overlay_transaction_id, Some(job.transaction_id));
    assert_eq!(job.identity().primary_transaction_id, None);
    assert_eq!(job.identity().cursor_transaction_id, None);
    let KmsValidationBase::Presented { mut snapshot, .. } = job.validation_base else { unreachable!() };
    let before = snapshot;
    let primary_token = before.primary.unwrap().pageflip_identity().token;
    assert!(!snapshot.confirm_overlay_retirement(job.token, before.revision));
    assert_eq!(snapshot, before);
    assert!(snapshot.confirm_overlay_retirement(primary_token, before.revision));
    assert_eq!(snapshot.primary, before.primary);
    assert_eq!(snapshot.cursor, before.cursor);
    assert_ne!(snapshot.revision, before.revision);
    assert!(!snapshot.confirm_overlay_retirement(primary_token, before.revision));
    job.overlay = super::KmsOverlayUpdate::Detach { plane_id: 8 };
    assert_eq!(job.validate_executable_contract(), Err(super::KmsCommitPayloadError::OverlayResourceMismatch));
    let (mut job, _) = overlay_retirement_job();
    job.test_policy.primary = KmsTestOnlyPolicy::Skip;
    assert!(job.validate_executable_contract().is_err());
    let (mut job, _) = overlay_retirement_job();
    job.validation_base = KmsValidationBase::Predecessor(test_job(7000).identity());
    assert!(job.validate_executable_contract().is_err());
}

#[test]
fn overlay_retirement_is_tested_submitted_and_acknowledged_without_primary_or_cursor_ownership() {
    let (job, descriptor) = overlay_retirement_job();
    let identity = job.identity();
    let tx = job.transaction_id;
    let token = job.token;
    let mut ledger = crate::native_output::presentation::ledger::OutputTransactionLedger::new();
    ledger.insert(descriptor.clone()).unwrap();
    ledger.mark_queued(tx, job.output_epoch.get(), job.queued_at).unwrap();
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(&handle, token.get(), |event| matches!(event, KmsWorkerEvent::Submitted { .. }));
    let ownership = events.iter().find_map(|event| match event { KmsWorkerEvent::Submitted { ownership } => Some(ownership), _ => None }).unwrap();
    assert!(ownership.job.validate_submitted_against(&descriptor).is_ok());
    ledger.mark_submitted(tx, token, ownership.submit_returned_at).unwrap();
    let requests = executor.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].test_only && !requests[1].test_only);
    drop(requests);
    let mut wrong = identity;
    wrong.overlay_transaction_id = None;
    assert!(handle.ack_pageflip_identity(wrong, tx).is_err());
    assert!(handle.inflight());
    handle.ack_pageflip_identity(identity, tx).unwrap();
    let accepted = ledger.accept_presented(tx, token, identity.output_generation,
        ownership.submit_returned_at, Some(7001)).unwrap();
    assert!(accepted.obligations().frame_batch_id().is_none());
    assert!(accepted.obligations().presentation_feedback_batch_id().is_none());
    ledger.finalize_terminal(accepted).unwrap();
    let metrics = handle.metrics_snapshot();
    assert_eq!(metrics.overlay_pageflip_acks, 1);
    assert_eq!(metrics.primary_pageflip_acks, 0);
    assert_eq!(metrics.cursor_pageflip_acks, 0);
    handle.request_quiesce();
    handle.join().unwrap();
}

fn future_overlay_retirement_job() -> (KmsCommitJob, crate::native_output::OutputTransaction) {
    use oblivion_one::native::presentation_deadline::MonotonicTimestampNs;
    use crate::native_output::presentation::{kms_timing::{KmsPresentationTiming, KmsSubmitWindow}, transaction::FramePresentationReservation};
    let (mut job, _) = overlay_retirement_job();
    let KmsValidationBase::Presented { snapshot, .. } = job.validation_base else { unreachable!() };
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) }, 0);
    let now = (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64;
    let mut target = fixed_target(&job);
    target.presentation_time = MonotonicTimestampNs::new(now + 100_000_000);
    target.physical_claim.presentation_time = target.presentation_time;
    target.submit_not_before = MonotonicTimestampNs::new(now);
    target.render_start_deadline = MonotonicTimestampNs::new(now);
    job.reservation = FramePresentationReservation::Fixed(target);
    job.presentation_timing = KmsPresentationTiming::Fixed(KmsSubmitWindow::try_new(now + 100_000_000, now, 1_000_000, 500_000).unwrap());
    job.queued_at = MonotonicTimestampNs::new(now);
    let descriptor = crate::native_output::OutputTransaction::overlay_retirement(job.output_id,
        job.transaction_id, job.output_epoch.get(), job.queued_at, target,
        snapshot.primary.unwrap().pageflip_identity().token, snapshot.revision, vec![8,9],
        oblivion_one::compositor::DrmContentType::Graphics).unwrap();
    job.owners = KmsBundleOwners::for_transaction(job.kind, Arc::new(descriptor.clone()), None, None).unwrap();
    (job, descriptor)
}

#[test]
fn optional_overlay_publication_rechecks_deadline_and_returns_exact_owner() {
    use super::{queue::KmsCommitEnqueueFailure, KmsWorkerAdmissionError, KmsServiceClass};
    let (job, _) = future_overlay_retirement_job();
    let identity = job.identity();
    let shared = Arc::new(super::queue::WorkerShared::new(super::queue::create_eventfd().unwrap()));
    let permit = shared.try_reserve().unwrap();
    shared.metrics.timing.record_service_class_dispatch(KmsServiceClass::OverlayDelta,
        job.output_epoch.get(), u64::MAX, 0);
    let error = permit.enqueue_opportunistic(job).unwrap_err();
    assert_eq!(error.failure, KmsCommitEnqueueFailure::Admission(KmsWorkerAdmissionError::DeadlineBudget));
    assert_eq!(error.job.identity(), identity);
    assert_eq!(shared.metrics.snapshot().deadline_publication_blocks, 1);
    assert_eq!(shared.metrics.snapshot().jobs_enqueued, 0);
    let state = shared.state.lock().unwrap();
    assert!(state.queued.is_none());
    drop(state);
    let permit = shared.try_reserve().unwrap();
    let now = super::thread::monotonic_now_ns();
    shared.metrics.timing.record_optional_congestion(error.job.output_epoch.get(), now);
    let busy = permit.enqueue_opportunistic(error.job).unwrap_err();
    assert_eq!(busy.job.identity(), identity);
    assert_eq!(busy.failure, KmsCommitEnqueueFailure::Admission(KmsWorkerAdmissionError::DriverCongestion));
    assert_eq!(shared.metrics.snapshot().deadline_congestion_blocks, 1);
    assert!(shared.try_reserve().is_ok());
}

#[test]
fn overlay_cursor_fusion_keeps_both_owners_under_one_token() {
    let (job, descriptor) = future_overlay_retirement_job();
    let carrier = job.identity();
    let tx = job.transaction_id;
    let token = job.token;
    let mut sidecar = test_sidecar(&job, 940, CursorSidecarCoupling::Independent);
    sidecar.revision = sidecar.revision.advance_motion();
    let sidecar_tx = sidecar.transaction.id();
    let sidecar_descriptor = sidecar.transaction.clone();
    let executor = Arc::new(RecordingExecutor::accepting());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let pause = handle.pause_collecting_sidecar_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    pause.wait_until_selected();
    let offered = handle.overlay_cursor_carrier();
    let result = handle.offer_cursor_sidecar_for_overlay(sidecar, carrier);
    pause.release();
    assert_eq!(offered.unwrap().bundle_identity, carrier);
    assert!(result.unwrap().is_none());
    let events = wait_for_fence_event(&handle, token.get(), |event| matches!(event,KmsWorkerEvent::Submitted { .. }));
    let ownership = events.iter().find_map(|event| match event {
        KmsWorkerEvent::Submitted { ownership } => Some(ownership), _ => None,
    }).unwrap();
    let identity = ownership.job.identity();
    assert_eq!(identity.overlay_transaction_id, Some(tx));
    assert_eq!(identity.cursor_transaction_id, Some(sidecar_tx));
    assert_eq!(identity.primary_transaction_id, None);
    assert!(ownership.job.validate_submitted_against(&descriptor).is_ok());
    let mut ledger = crate::native_output::presentation::ledger::OutputTransactionLedger::new();
    for descriptor in [descriptor, sidecar_descriptor.as_ref().clone()] {
        let id = descriptor.id();
        ledger.insert(descriptor).unwrap();
        ledger.mark_queued(id, identity.output_generation, ownership.job.queued_at).unwrap();
        ledger.mark_submitted(id, token, ownership.submit_returned_at).unwrap();
        let completed = ledger.accept_presented(id, token, identity.output_generation,
            ownership.submit_returned_at, Some(7001)).unwrap();
        ledger.finalize_terminal(completed).unwrap();
    }
    let requests = executor.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].test_only && !requests[1].test_only);
    assert_eq!(requests[0].cursor, KmsCursorUpdate::Disable);
    assert_eq!(requests[1].cursor, KmsCursorUpdate::Disable);
    drop(requests);
    handle.ack_pageflip_identity(identity, tx).unwrap();
    assert_eq!(handle.metrics_snapshot().cursor_fusion_with_overlays_submitted, 1);
    assert_eq!(handle.metrics_snapshot().overlay_pageflip_acks, 1);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn overlay_cursor_test_rejection_restores_original_overlay_and_returns_cursor() {
    let (job, descriptor) = future_overlay_retirement_job();
    let identity = job.identity();
    let tx = job.transaction_id;
    let token = job.token;
    let mut sidecar = test_sidecar(&job, 941, CursorSidecarCoupling::Independent);
    sidecar.revision = sidecar.revision.advance_motion();
    let id = sidecar.id;
    let executor = Arc::new(RecordingExecutor::accepting());
    *executor.test_outcomes.lock().unwrap() = VecDeque::from([
        Err(oblivion_one::native::kms::AtomicKmsErrorKind::TestOnlyRejected), Ok(()),
    ]);
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let pause = handle.pause_collecting_sidecar_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    pause.wait_until_selected();
    let result = handle.offer_cursor_sidecar_for_overlay(sidecar, identity);
    pause.release();
    assert!(result.unwrap().is_none());
    let events = wait_for_fence_event(&handle, token.get(), |event| matches!(event,KmsWorkerEvent::Submitted { .. }));
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::CursorSidecarReturned { sidecar,.. } if sidecar.id == id)));
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::Submitted { ownership }
        if ownership.job.identity() == identity && ownership.job.validate_submitted_against(&descriptor).is_ok())));
    let requests = executor.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].cursor, KmsCursorUpdate::Disable);
    assert_eq!(requests[1].cursor, KmsCursorUpdate::Unchanged);
    assert_eq!(requests[2].cursor, KmsCursorUpdate::Unchanged);
    drop(requests);
    handle.ack_pageflip_identity(identity, tx).unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn overlay_retirement_rejected_test_does_not_submit() {
    let (job, _) = overlay_retirement_job();
    let executor = Arc::new(RecordingExecutor::accepting());
    *executor.test_outcomes.lock().unwrap() = VecDeque::from([Err(oblivion_one::native::kms::AtomicKmsErrorKind::TestOnlyRejected)]);
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let token = job.token;
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(&handle, token.get(), |event| matches!(event, KmsWorkerEvent::TestRejected { .. }));
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::TestRejected { job, .. } if job.token == token)));
    assert_eq!(executor.requests.lock().unwrap().len(), 1);
    assert!(!handle.inflight());
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn required_split_overlay_rejection_cannot_fall_back_to_incomplete_primary() {
    use crate::egl_renderer::primary_coverage::PrimaryCoverage;
    use crate::native_output::scanout::{OverlayPlaneLease, KmsBufferOwners, test_direct_primary_framebuffer};
    use oblivion_one::native::{kms::{AtomicKmsErrorKind, AtomicPlaneGeometry, FramebufferId}, presentation_deadline::PresentationTargetReason};
    let executor = Arc::new(RecordingExecutor::accepting());
    *executor.test_outcomes.lock().unwrap() = VecDeque::from([Err(AtomicKmsErrorKind::TestOnlyRejected)]);
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let mut job = test_job(7100);
    job.kind = crate::native_output::runtime::AtomicCommitKind::CompositedPrimary {
        transaction_id: job.transaction_id, frame_id: 7100, framebuffer_id: 42,
    };
    let mut target = fixed_target(&job);
    target.reason = PresentationTargetReason::Normal;
    target.estimated = false;
    target.selection_evidence.binding = true;
    job.reservation = crate::native_output::FramePresentationReservation::Fixed(target);
    job.test_policy.primary = KmsTestOnlyPolicy::Required;
    let geometry = AtomicPlaneGeometry::window_at(10,10,20,20).unwrap();
    let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (fb, buffer, cleanup) = test_direct_primary_framebuffer(70);
    job.overlay = super::KmsOverlayUpdate::Attach {
        framebuffer: FramebufferId::new(70).unwrap(), geometry,
        lease: OverlayPlaneLease::new(8, 1, geometry, buffer, fb, live.clone(), &KmsBufferOwners::default()),
    };
    job.primary_coverage = PrimaryCoverage::split(100,100,&job.overlay.kms_updates().unwrap()).unwrap();
    assert!(job.validate_executable_contract().is_ok());
    let overlay = std::mem::take(&mut job.overlay);
    assert_eq!(job.validate_executable_contract(), Err(super::KmsCommitPayloadError::MissingRequiredOverlayCoverage));
    job.overlay = overlay;
    let token = job.token;
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(&handle, token.get(), |event| matches!(event, KmsWorkerEvent::TestRejected { .. }));
    assert!(events.iter().any(|event| matches!(event, KmsWorkerEvent::TestRejected { job, .. }
        if !job.primary_coverage.is_complete() && job.primary_coverage.covers_with(&job.overlay.kms_updates().unwrap()))));
    assert_eq!(executor.requests.lock().unwrap().len(), 1);
    assert!(!handle.inflight());
    assert_eq!(live.load(std::sync::atomic::Ordering::Acquire), 1);
    drop(events);
    assert_eq!(cleanup.load(std::sync::atomic::Ordering::Acquire), 1);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn overlay_property_delta_evidence_is_published_only_after_exact_pageflip() {
    use crate::native_output::scanout::{OverlayPlaneLease, KmsBufferOwners, test_direct_primary_framebuffer};
    use oblivion_one::native::kms::{AtomicOverlayUpdate, AtomicPlaneGeometry, FramebufferId};
    #[derive(Default)]
    struct DeltaExecutor {
        proofs: Mutex<Vec<Vec<AtomicOverlayUpdate>>>,
    }
    impl KmsCommitExecutor for DeltaExecutor {
        fn property_deltas_enabled(&self) -> bool { true }
        fn submit(&self, _: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
            self.proofs.lock().unwrap().push(Vec::new());
            Ok(KmsWorkerSubmission { out_fence: None, omitted_properties: 0 })
        }
        fn submit_with_confirmed_planes(&self, _: &KmsCommitJob,
            _: Option<(oblivion_one::compositor::OutputPresentationMode, oblivion_one::compositor::DrmContentType)>,
            overlays: &[AtomicOverlayUpdate]) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
            self.proofs.lock().unwrap().push(overlays.to_vec());
            Ok(KmsWorkerSubmission { out_fence: None, omitted_properties: 0 })
        }
    }
    let executor = Arc::new(DeltaExecutor::default());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let (fb, buffer, _cleanup) = test_direct_primary_framebuffer(70);
    let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let owners = KmsBufferOwners::default();
    let geometry = AtomicPlaneGeometry::window_at(10,10,20,20).unwrap();
    let make = |token| {
        let mut job = test_job(token);
        job.kind = crate::native_output::runtime::AtomicCommitKind::CompositedPrimary {
            transaction_id: job.transaction_id, frame_id: token, framebuffer_id: 42,
        };
        job.overlay = super::KmsOverlayUpdate::Attach {
            framebuffer: FramebufferId::new(70).unwrap(), geometry,
            lease: OverlayPlaneLease::new(8,1,geometry,buffer.clone(),fb.clone(),live.clone(),&owners),
        };
        job
    };
    let first = make(7200);
    let first_identity = first.identity();
    let first_tx = first.transaction_id;
    let attach = first.overlay.kms_update().unwrap();
    reserve_for_test(&handle, first.kind).enqueue(first).unwrap();
    let first_events = wait_for_fence_event(&handle,7200,|event| matches!(event,KmsWorkerEvent::Submitted{..}));
    assert_eq!(handle.overlay_delta_state_for_test(), (vec![], vec![attach]));
    let mut second = make(7201);
    let second_identity = second.identity();
    let second_tx = second.transaction_id;
    second.validation_base = KmsValidationBase::Predecessor(first_identity);
    reserve_for_test(&handle,second.kind).enqueue(second).unwrap();
    handle.ack_pageflip_identity(first_identity,first_tx).unwrap();
    let second_events = wait_for_fence_event(&handle,7201,|event| matches!(event,KmsWorkerEvent::Submitted{..}));
    assert_eq!(*executor.proofs.lock().unwrap(), vec![vec![],vec![attach]]);
    handle.ack_pageflip_identity(second_identity,second_tx).unwrap();
    handle.disable_property_deltas();
    assert_eq!(handle.overlay_delta_state_for_test(), (vec![], vec![]));
    let mut third = make(7202);
    third.validation_base = KmsValidationBase::Predecessor(second_identity);
    let third_identity = third.identity();
    let third_tx = third.transaction_id;
    reserve_for_test(&handle,third.kind).enqueue(third).unwrap();
    let third_events = wait_for_fence_event(&handle,7202,|event| matches!(event,KmsWorkerEvent::Submitted{..}));
    assert_eq!(*executor.proofs.lock().unwrap(), vec![vec![],vec![attach],vec![]]);
    handle.ack_pageflip_identity(third_identity,third_tx).unwrap();
    drop((first_events,second_events,third_events));
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn redundant_overlay_detach_proof_follows_pageflip_and_disarm() {
    use oblivion_one::native::kms::{AtomicOverlayUpdate, PlaneId};
    #[derive(Default)]
    struct DetachExecutor { proofs: Mutex<Vec<Vec<AtomicOverlayUpdate>>> }
    impl KmsCommitExecutor for DetachExecutor {
        fn property_deltas_enabled(&self) -> bool { true }
        fn submit(&self, _: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
            self.proofs.lock().unwrap().push(Vec::new());
            Ok(KmsWorkerSubmission { out_fence: None, omitted_properties: 0 })
        }
        fn submit_with_confirmed_planes(&self, _: &KmsCommitJob,
            _: Option<(oblivion_one::compositor::OutputPresentationMode, oblivion_one::compositor::DrmContentType)>,
            overlays: &[AtomicOverlayUpdate]) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
            self.proofs.lock().unwrap().push(overlays.to_vec());
            Ok(KmsWorkerSubmission { out_fence: None, omitted_properties: 0 })
        }
    }
    let executor = Arc::new(DetachExecutor::default());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let mut prior = None;
    let detach = AtomicOverlayUpdate::Detach { plane_id: PlaneId::new(8).unwrap() };
    for token in 7350..7353 {
        let mut job = test_job(token);
        job.overlay = super::KmsOverlayUpdate::Detach { plane_id: 8 };
        if let Some(base) = prior { job.validation_base = KmsValidationBase::Predecessor(base); }
        let identity = job.identity();
        let transaction = job.transaction_id;
        reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
        let events = wait_for_fence_event(&handle, token, |event| matches!(event, KmsWorkerEvent::Submitted { .. }));
        handle.ack_pageflip_identity(identity, transaction).unwrap();
        drop(events);
        if token == 7351 { handle.disable_property_deltas(); }
        prior = Some(identity);
    }
    assert_eq!(*executor.proofs.lock().unwrap(), vec![vec![], vec![detach], vec![]]);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn coalescing_burst_keeps_one_owner_and_returns_each_replaced_identity() {
    let shared = Arc::new(super::queue::WorkerShared::new(super::queue::create_eventfd().unwrap()));
    let job = test_job(335);
    let mut previous = None;
    let mut revision = crate::native_output::presentation::plane::CursorRevision::initial();
    for token in 9000..9512 {
        let mut sidecar = test_sidecar(&job, token, CursorSidecarCoupling::Independent);
        sidecar.revision = revision;
        revision = revision.advance_motion();
        let id = sidecar.id;
        let replaced = shared.offer_cursor_sidecar(sidecar).unwrap();
        assert_eq!(replaced.map(|owner| owner.id), previous);
        assert_eq!(shared.state.lock().unwrap().cursor_sidecar.len(), 1);
        previous = Some(id);
    }
    assert_eq!(shared.state.lock().unwrap().cursor_sidecar.take().map(|owner| owner.id), previous);
    assert_eq!(shared.metrics.snapshot().cursor_coalescing_compatible, 511);
    assert_eq!(shared.metrics.snapshot().cursor_sidecars_replaced, 511);
}

#[test]
fn optional_overlay_test_cache_reuses_only_confirmed_framebuffer_transitions() {
    use crate::native_output::presentation::{
        pipeline::PresentedPrimaryState, plane::{PresentedPlaneSnapshot,PlanePageflipIdentity,PlaneStateRevision},
    };
    use crate::native_output::scanout::{OverlayPlaneLease,KmsBufferOwners,test_direct_primary_framebuffer};
    use oblivion_one::native::{kms::{AtomicPlaneGeometry,FramebufferId,PageFlipToken},
        presentation_deadline::PresentationTargetReason};
    use std::num::NonZeroU64;
    #[derive(Default)]
    struct CacheExecutor { tests: Mutex<Vec<u64>>, submits: Mutex<Vec<u64>> }
    impl KmsCommitExecutor for CacheExecutor {
        fn property_deltas_enabled(&self) -> bool { true }
        fn test_only(&self, job: &KmsCommitJob) -> Result<(),KmsWorkerSubmitFailure> {
            self.tests.lock().unwrap().push(job.token.get());
            Ok(())
        }
        fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission,KmsWorkerSubmitFailure> {
            self.submits.lock().unwrap().push(job.token.get());
            Ok(KmsWorkerSubmission{out_fence:None,omitted_properties:0})
        }
    }
    let executor = Arc::new(CacheExecutor::default());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let (fb,buffer,_cleanup) = test_direct_primary_framebuffer(70);
    let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let owners = KmsBufferOwners::default();
    let geometry = AtomicPlaneGeometry::window_at(10,10,20,20).unwrap();
    let mut prior_token = None;
    let mut prior_fb = 0;
    for (index, framebuffer) in [41,42,41,42,41,42].into_iter().enumerate() {
        let raw = 8100 + index as u64;
        let mut job = test_job(raw);
        job.kind = crate::native_output::runtime::AtomicCommitKind::CompositedPrimary {
            transaction_id:job.transaction_id,frame_id:raw,framebuffer_id:framebuffer,
        };
        let mut target = fixed_target(&job);
        target.reason = PresentationTargetReason::Normal;
        target.estimated = false;
        target.selection_evidence.binding = true;
        job.reservation = crate::native_output::FramePresentationReservation::Fixed(target);
        let revision = PlaneStateRevision::new(NonZeroU64::new(index as u64+1).unwrap());
        let primary = prior_token.map(|token: PageFlipToken| PresentedPrimaryState::Composed {
            transaction_id:test_job(token.get()).transaction_id,token,
            pageflip:PlanePageflipIdentity::from_pageflip(token,1,job.crtc_id),
            slot:crate::native_output::OutputSlotId::new(0).unwrap(),
            framebuffer_id:prior_fb,pool_generation:1,presentation_serial:index as u64,
        });
        let mut snapshot = PresentedPlaneSnapshot::legacy(primary);
        snapshot.revision = revision;
        job.validation_base = KmsValidationBase::Presented {
            snapshot,output_id:job.output_id,output_generation:1,crtc_id:job.crtc_id,
        };
        job.primary = KmsPrimaryUpdate::Framebuffer {
            framebuffer:FramebufferId::new(framebuffer).unwrap(),in_fence:None,request_out_fence:false,
        };
        let descriptor = crate::native_output::OutputTransaction::composited(
            job.output_id,job.transaction_id,1,job.queued_at,target,
            oblivion_one::native::scheduler::NativeOutputPacingMode::ReactiveDouble,
            raw,raw,1,crate::native_output::OutputSlotId::new(0).unwrap(),framebuffer,None,
            oblivion_one::compositor::CompositorFrameBatchId::new(NonZeroU64::new(raw).unwrap()),
        ).unwrap();
        job.owners = KmsBundleOwners::for_transaction(job.kind,Arc::new(descriptor),None,None).unwrap();
        job.test_policy = KmsCommitTestPolicy::from_primary(if index==4 {KmsTestOnlyPolicy::Required} else {KmsTestOnlyPolicy::Skip});
        job.overlay = super::KmsOverlayUpdate::Attach {
            framebuffer:FramebufferId::new(70).unwrap(),geometry,
            lease:OverlayPlaneLease::new(8,1,geometry,buffer.clone(),fb.clone(),live.clone(),&owners),
        };
        handle.set_established_presented_base(revision,1,job.crtc_id);
        let identity = job.identity();
        let tx = job.transaction_id;
        let token = job.token;
        reserve_for_test(&handle,job.kind).enqueue(job).unwrap();
        let events = wait_for_fence_event(&handle,raw,|event| matches!(event,KmsWorkerEvent::Submitted{..}));
        assert!(events.iter().any(|event| matches!(event,KmsWorkerEvent::Submitted{..})));
        handle.ack_pageflip_identity(identity,tx).unwrap();
        prior_token = Some(token);
        prior_fb = framebuffer;
        // Explicitly required tests break the cache chain, and disabling
        // property-delta proof cannot preserve a cached transition.
        if index==4 { handle.disable_property_deltas(); }
        drop(events);
    }
    assert_eq!(*executor.submits.lock().unwrap(),vec![8100,8101,8102,8103,8104,8105]);
    assert_eq!(*executor.tests.lock().unwrap(),vec![8100,8101,8102,8104,8105]);
    assert_eq!(handle.metrics_snapshot().overlay_test_cache_hits,1);
    handle.request_quiesce();
    handle.join().unwrap();
}


#[test]
fn overlay_test_cache_invalidates_color_and_classifies_rejected_revalidation() {
    use crate::native_output::presentation::{
        pipeline::PresentedPrimaryState, plane::{PresentedPlaneSnapshot,PlanePageflipIdentity,PlaneStateRevision},
    };
    use crate::native_output::scanout::{OverlayPlaneLease,KmsBufferOwners,test_direct_primary_framebuffer};
    use oblivion_one::native::{kms::{AtomicPlaneGeometry,FramebufferId,PageFlipToken},
        presentation_deadline::PresentationTargetReason};
    use std::num::NonZeroU64;
    #[derive(Default)]
    struct CacheExecutor {
        tests: Mutex<Vec<u64>>, submits: Mutex<Vec<u64>>,
        color_revision: std::sync::atomic::AtomicU64,
    }
    impl KmsCommitExecutor for CacheExecutor {
        fn property_deltas_enabled(&self) -> bool { true }
        fn overlay_test_color_revision(&self) -> Option<u64> {
            Some(self.color_revision.load(std::sync::atomic::Ordering::Acquire))
        }
        fn test_only(&self, job: &KmsCommitJob) -> Result<(),KmsWorkerSubmitFailure> {
            self.tests.lock().unwrap().push(job.token.get());
            if job.token.get()==8107 {
                return Err(KmsWorkerSubmitFailure::new(oblivion_one::native::kms::AtomicKmsErrorKind::TestOnlyRejected,"revalidation rejected"));
            }
            Ok(())
        }
        fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission,KmsWorkerSubmitFailure> {
            self.submits.lock().unwrap().push(job.token.get());
            if job.token.get()==8107 {
                return Err(KmsWorkerSubmitFailure::new(oblivion_one::native::kms::AtomicKmsErrorKind::Busy,"cached submit busy"));
            }
            Ok(KmsWorkerSubmission{out_fence:None,omitted_properties:0})
        }
    }
    let executor = Arc::new(CacheExecutor::default());
    let handle = KmsCommitWorkerHandle::start(executor.clone()).unwrap();
    let (fb,buffer,_cleanup) = test_direct_primary_framebuffer(70);
    let live = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let owners = KmsBufferOwners::default();
    let geometry = AtomicPlaneGeometry::window_at(10,10,20,20).unwrap();
    let mut prior_token = None;
    let mut prior_fb = 0;
    for (index, framebuffer) in [41,42,41,42,41,42,41,42].into_iter().enumerate() {
        let raw = 8100 + index as u64;
        let mut job = test_job(raw);
        job.kind = crate::native_output::runtime::AtomicCommitKind::CompositedPrimary {
            transaction_id:job.transaction_id,frame_id:raw,framebuffer_id:framebuffer,
        };
        let mut target = fixed_target(&job);
        target.reason = PresentationTargetReason::Normal;
        target.estimated = false;
        target.selection_evidence.binding = true;
        job.reservation = crate::native_output::FramePresentationReservation::Fixed(target);
        let revision = PlaneStateRevision::new(NonZeroU64::new(index as u64+1).unwrap());
        let primary = prior_token.map(|token: PageFlipToken| PresentedPrimaryState::Composed {
            transaction_id:test_job(token.get()).transaction_id,token,
            pageflip:PlanePageflipIdentity::from_pageflip(token,1,job.crtc_id),
            slot:crate::native_output::OutputSlotId::new(0).unwrap(),
            framebuffer_id:prior_fb,pool_generation:1,presentation_serial:index as u64,
        });
        let mut snapshot = PresentedPlaneSnapshot::legacy(primary);
        snapshot.revision = revision;
        job.validation_base = KmsValidationBase::Presented {
            snapshot,output_id:job.output_id,output_generation:1,crtc_id:job.crtc_id,
        };
        job.primary = KmsPrimaryUpdate::Framebuffer {
            framebuffer:FramebufferId::new(framebuffer).unwrap(),in_fence:None,request_out_fence:false,
        };
        let descriptor = crate::native_output::OutputTransaction::composited(
            job.output_id,job.transaction_id,1,job.queued_at,target,
            oblivion_one::native::scheduler::NativeOutputPacingMode::ReactiveDouble,
            raw,raw,1,crate::native_output::OutputSlotId::new(0).unwrap(),framebuffer,None,
            oblivion_one::compositor::CompositorFrameBatchId::new(NonZeroU64::new(raw).unwrap()),
        ).unwrap();
        job.owners = KmsBundleOwners::for_transaction(job.kind,Arc::new(descriptor),None,None).unwrap();
        job.test_policy = KmsCommitTestPolicy::from_primary(KmsTestOnlyPolicy::Skip);
        if index==4 {
            executor.color_revision.store(2,std::sync::atomic::Ordering::Release);
        }
        job.overlay = super::KmsOverlayUpdate::Attach {
            framebuffer:FramebufferId::new(70).unwrap(),geometry,
            lease:OverlayPlaneLease::new(8,1,geometry,buffer.clone(),fb.clone(),live.clone(),&owners),
        };
        handle.set_established_presented_base(revision,1,job.crtc_id);
        let identity = job.identity();
        let tx = job.transaction_id;
        let token = job.token;
        reserve_for_test(&handle,job.kind).enqueue(job).unwrap();
        let events = wait_for_fence_event(&handle,raw,|event|
            matches!(event,KmsWorkerEvent::Submitted{..}|KmsWorkerEvent::TestRejected{..}|KmsWorkerEvent::SubmitRejected{..}));
        if index==7 {
            assert!(events.iter().any(|event| matches!(event,KmsWorkerEvent::TestRejected{..})));
            assert!(!handle.inflight());
            drop(events);
            break;
        }
        assert!(events.iter().any(|event| matches!(event,KmsWorkerEvent::Submitted{..})));
        handle.ack_pageflip_identity(identity,tx).unwrap();
        prior_token = Some(token);
        prior_fb = framebuffer;
        drop(events);
    }
    assert_eq!(*executor.submits.lock().unwrap(),vec![8100,8101,8102,8103,8104,8105,8106,8107]);
    assert_eq!(*executor.tests.lock().unwrap(),vec![8100,8101,8102,8104,8105,8107]);
    assert_eq!(handle.metrics_snapshot().overlay_test_cache_hits,3);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn coherent_activity_snapshot_distinguishes_reserved_sidecar_executing_and_inflight() {
    let handle = KmsCommitWorkerHandle::start(Arc::new(RecordingExecutor::accepting())).unwrap();
    let job = test_job(8301);
    assert_eq!(handle.activity_snapshot(), (0,false,false));
    assert!(handle.transport_idle());
    assert!(handle.cursor_admission_idle());
    let permit = reserve_for_test(&handle,job.kind);
    assert!(handle.transport_idle());
    assert!(!handle.cursor_admission_idle());
    drop(permit);
    let sidecar = test_sidecar(&job,8302,CursorSidecarCoupling::Independent);
    assert!(offer_sidecar(&handle,sidecar).is_none());
    assert!(handle.cursor_admission_idle());
    assert!(!handle.independent_admission_idle());
    assert!(handle.take_pending_cursor_sidecar().is_some());
    let pause = handle.pause_after_dequeue_for_test();
    let identity=job.identity();
    let tx=job.transaction_id;
    reserve_for_test(&handle,job.kind).enqueue(job).unwrap();
    pause.wait_until_selected();
    let executing = handle.activity_snapshot();
    let cursor_idle = handle.cursor_admission_idle();
    pause.release();
    assert_eq!(executing,(0,true,false));
    assert!(!cursor_idle);
    let events=wait_for_fence_event(&handle,8301,|event| matches!(event,KmsWorkerEvent::Submitted{..}));
    assert_eq!(handle.activity_snapshot(),(0,true,true));
    handle.ack_pageflip_identity(identity,tx).unwrap();
    assert_eq!(handle.activity_snapshot(),(0,false,false));
    assert!(handle.cursor_admission_idle());
    drop(events);
    handle.request_quiesce();
    handle.join().unwrap();
    assert!(!handle.cursor_admission_idle());
}
