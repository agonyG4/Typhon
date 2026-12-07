use super::task4_tests::test_sidecar;
use super::tests::{
    ScriptedExecutor, reserve_for_test, test_job, wait_for_fence_event, wait_for_inflight,
};
use super::thread::{
    KmsCommitExecutor, KmsWorkerSubmission, KmsWorkerSubmitFailure, held_wake_at_with,
};
use super::timing::KmsServiceClass;
use super::{
    CursorSidecarCoupling, KmsCommitJob, KmsCommitWorkerHandle, KmsTestOnlyPolicy,
    KmsValidationBase, KmsWorkerEvent,
};
use crate::native_output::pacing::NativeFramePacing;
use crate::native_output::presentation::kms_timing::{KmsPresentationTiming, KmsSubmitWindow};
use crate::native_output::presentation::transaction::{
    FramePresentationReservation, VariablePresentationReservation,
};
use crate::native_output::runtime::AtomicCommitKind;
use crate::native_output::scanout::{OutputFrameIdentitySnapshot, OutputFrameKey, OutputSlotId};
use oblivion_one::native::buffering::PresentationOpportunity;
use oblivion_one::native::kms::AtomicKmsErrorKind;
use oblivion_one::native::presentation_deadline::{MonotonicTimestampNs, PresentationTargetReason};
use oblivion_one::native::presentation_timing::PresentationTiming;
use oblivion_one::native::scheduler::NativeOutputPacingMode;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn monotonic_now_ns_for_test() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) },
        0
    );
    (time.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(time.tv_nsec as u64)
}

fn wait_until_monotonic_ns(deadline_ns: u64) {
    while monotonic_now_ns_for_test() < deadline_ns {
        std::thread::yield_now();
    }
}

fn test_submit_window(target_presentation_ns: u64, dispatch_budget_ns: u64) -> KmsSubmitWindow {
    KmsSubmitWindow::try_new(target_presentation_ns, 0, dispatch_budget_ns, 0)
        .expect("test submit window should be reachable")
}

fn set_fixed_window(job: &mut KmsCommitJob, window: KmsSubmitWindow) {
    job.presentation_timing = KmsPresentationTiming::Fixed(window);
}

fn fixed_window(job: &KmsCommitJob) -> KmsSubmitWindow {
    job.fixed_submit_window()
        .expect("test job has fixed timing")
}

fn binding_test_job(token: u64) -> KmsCommitJob {
    let mut job = test_job(token);
    let FramePresentationReservation::Fixed(mut target) = job.reservation else {
        panic!("test job has a fixed reservation");
    };
    target.reason = PresentationTargetReason::Normal;
    job.reservation = FramePresentationReservation::Fixed(target);
    job
}

fn pacing_test_physical_identity(frame_id: u64) -> OutputFrameIdentitySnapshot {
    OutputFrameIdentitySnapshot {
        output_id: oblivion_one::core::OutputId::from_raw(1).expect("test output id"),
        frame_id,
        protocol_batch_id: oblivion_one::compositor::CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(frame_id).unwrap(),
        ),
        transaction_id: crate::native_output::OutputTransactionId::new(
            std::num::NonZeroU64::new(frame_id).unwrap(),
        ),
        slot: OutputSlotId::new(1).unwrap(),
        framebuffer_id: oblivion_one::native::kms::FramebufferId::new(frame_id as u32).unwrap(),
        render_generation: frame_id,
        pool_generation: 1,
        reservation: crate::native_output::presentation::transaction::test_deferred_o1_reservation(
        ),
    }
}

#[derive(Debug)]
struct WorkerPacingTestExecutor {
    reject_test_only: bool,
}

impl KmsCommitExecutor for WorkerPacingTestExecutor {
    fn test_only(&self, _job: &KmsCommitJob) -> Result<(), KmsWorkerSubmitFailure> {
        if self.reject_test_only {
            Err(KmsWorkerSubmitFailure::new(
                AtomicKmsErrorKind::TestOnlyRejected,
                "worker pacing rejection test",
            ))
        } else {
            Ok(())
        }
    }

    fn submit(&self, _job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        Ok(KmsWorkerSubmission {
            out_fence: None,
            omitted_properties: 0,
        })
    }
}

#[test]
fn predecessor_blocked_successor_overrun_does_not_train_dispatch_tail_guard() {
    let executor = Arc::new(WorkerPacingTestExecutor {
        reject_test_only: false,
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let now_ns = monotonic_now_ns_for_test();

    let mut predecessor = binding_test_job(7_010);
    set_fixed_window(
        &mut predecessor,
        test_submit_window(now_ns.saturating_add(1_000_000_000), 1_000_000_000),
    );
    let predecessor_identity = predecessor.identity();
    let predecessor_token = predecessor.token;
    let predecessor_transaction = predecessor.transaction_id;

    let planned_worker_wake_at = now_ns.saturating_add(50_000_000);
    let mut successor = binding_test_job(7_011);
    successor.validation_base = KmsValidationBase::Predecessor(predecessor_identity);
    set_fixed_window(
        &mut successor,
        test_submit_window(planned_worker_wake_at, 0),
    );
    let successor_window = fixed_window(&successor);
    let successor_queued_at = monotonic_now_ns_for_test();
    successor.queued_at = MonotonicTimestampNs::new(successor_queued_at);

    let predecessor_dequeue_pause = handle.pause_after_dequeue_for_test();
    reserve_for_test(&handle, predecessor.kind)
        .enqueue(predecessor)
        .unwrap();
    predecessor_dequeue_pause.wait_until_selected();

    assert!(successor_queued_at <= successor_window.worker_wake_at_ns());
    reserve_for_test(&handle, successor.kind)
        .enqueue(successor)
        .unwrap();
    predecessor_dequeue_pause.release();
    wait_for_fence_event(
        &handle,
        7_010,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 7_010),
    );

    let successor_dequeue_pause = handle.pause_after_dequeue_for_test();
    wait_until_monotonic_ns(planned_worker_wake_at);
    assert_eq!(handle.queue_depth(), 1);
    assert!(handle.inflight());
    handle
        .ack_pageflip(predecessor_token, predecessor_transaction, 1)
        .unwrap();
    successor_dequeue_pause.wait_until_selected();
    assert_eq!(handle.queue_depth(), 0);
    successor_dequeue_pause.release();

    wait_for_fence_event(
        &handle,
        7_011,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 7_011),
    );
    let timing = handle.metrics_snapshot().timing;
    assert!(timing.dispatch_deadline_overrun_ns > 0);
    assert_eq!(timing.dispatch_tail_guard_ns, 0);
    assert_eq!(
        timing.dispatch_tail_guard_increases, 0,
        "a successor blocked by its predecessor must not train the dispatch tail guard"
    );

    handle
        .ack_pageflip(test_job(7_011).token, test_job(7_011).transaction_id, 1)
        .unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn variable_worker_waits_for_earliest_submit_without_fixed_deadline_training() {
    let executor = Arc::new(WorkerPacingTestExecutor {
        reject_test_only: false,
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let queued_at = monotonic_now_ns_for_test();
    let earliest_submit_ns = queued_at.saturating_add(10_000_000);
    let earliest_present_ns = queued_at.saturating_add(15_000_000);
    let preferred_present_ns = queued_at.saturating_add(18_000_000);
    let opportunity = PresentationOpportunity::new(
        oblivion_one::native::buffering::PresentationOpportunityId::new(1, 80_100),
        PresentationTiming::VrrWindow {
            anchor: MonotonicTimestampNs::new(queued_at),
            earliest_present: MonotonicTimestampNs::new(earliest_present_ns),
            presentation_not_before: None,
            preferred_present: MonotonicTimestampNs::new(preferred_present_ns),
            service_deadline: None,
            shortest_interval: Duration::from_millis(6),
            longest_interval: Some(Duration::from_millis(20)),
        },
    );
    let mut job = test_job(80_100);
    job.reservation = FramePresentationReservation::Variable(
        VariablePresentationReservation::try_new(
            opportunity,
            PresentationTargetReason::CommitTiming,
        )
        .expect("test opportunity is variable refresh"),
    );
    job.presentation_timing = KmsPresentationTiming::variable(earliest_submit_ns);
    job.queued_at = MonotonicTimestampNs::new(queued_at);

    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(
        &handle,
        80_100,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 80_100),
    );
    let ownership = events
        .iter()
        .find_map(|event| match event {
            KmsWorkerEvent::Submitted { ownership } => Some(ownership),
            _ => None,
        })
        .expect("variable job was submitted");
    assert!(ownership.actual_worker_wait_returned_at.get() >= earliest_submit_ns);
    assert_eq!(
        ownership.job.variable_preferred_present_ns(),
        Some(preferred_present_ns)
    );
    assert_eq!(
        ownership
            .job
            .presentation_timing
            .fixed_deadline_miss_at(preferred_present_ns.saturating_add(1)),
        None
    );
    assert!(ownership.dispatch_tail_observation.is_none());
    let metrics = handle.metrics_snapshot();
    assert_eq!(metrics.timing.late_after_ioctl, 0);
    assert_eq!(metrics.timing.dispatch_tail_guard_increases, 0);

    handle
        .ack_pageflip(test_job(80_100).token, test_job(80_100).transaction_id, 1)
        .unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn vrr_overlap_expired_during_worker_wait_is_not_submitted() {
    use oblivion_one::native::vrr_window::VrrOverlapContext;
    let handle=KmsCommitWorkerHandle::start(Arc::new(WorkerPacingTestExecutor {reject_test_only:false})).unwrap();
    let queued=monotonic_now_ns_for_test();
    let earliest=queued+10_000_000;
    let opportunity=PresentationOpportunity::new(
        oblivion_one::native::buffering::PresentationOpportunityId::new(1,80_101),
        PresentationTiming::VrrWindow {
            anchor:MonotonicTimestampNs::new(queued),
            earliest_present:MonotonicTimestampNs::new(earliest),
            presentation_not_before:None,
            preferred_present:MonotonicTimestampNs::new(earliest),
            service_deadline:None,
            shortest_interval:Duration::from_millis(6),
            longest_interval:Some(Duration::from_millis(20)),
        }
    );
    let mut job=test_job(80_101);
    job.reservation=FramePresentationReservation::Variable(
        VariablePresentationReservation::try_new(opportunity,PresentationTargetReason::ReactiveDouble).unwrap()
            .with_overlap_origin().with_overlap_context(Some(VrrOverlapContext {
                owner_root:7,owner_generation:Some((1,1)),
                output_generation:1,admitted_at:MonotonicTimestampNs::new(queued),
                expires_at:MonotonicTimestampNs::new(queued+1_000_000),
            }))
    );
    job.presentation_timing=KmsPresentationTiming::variable(earliest);
    job.queued_at=MonotonicTimestampNs::new(queued);
    reserve_for_test(&handle,job.kind).enqueue(job).unwrap();
    let events=wait_for_fence_event(&handle,80_101,|event| matches!(event,
        KmsWorkerEvent::ValidationBaseInvalidated { reason:super::thread::ValidationBaseInvalidationReason::SpeculativeExpired,.. }));
    assert!(!events.iter().any(|event| matches!(event,KmsWorkerEvent::Submitted {..})));
    assert_eq!(handle.metrics_snapshot().jobs_submitted,0);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn vrr_overlap_rejects_owner_generation_changed_before_submit() {
    use oblivion_one::native::vrr_window::VrrOverlapContext;
    use std::sync::atomic::{AtomicU64, Ordering};
    let handle = KmsCommitWorkerHandle::start(Arc::new(WorkerPacingTestExecutor {
        reject_test_only: false,
    })).unwrap();
    let epoch = Arc::new(AtomicU64::new(1));
    handle.bind_vrr_owner_epoch(epoch.clone());
    let queued = monotonic_now_ns_for_test();
    let earliest = queued + 10_000_000;
    let opportunity = PresentationOpportunity::new(
        oblivion_one::native::buffering::PresentationOpportunityId::new(1,80_102),
        PresentationTiming::VrrWindow {
            anchor: MonotonicTimestampNs::new(queued),
            earliest_present: MonotonicTimestampNs::new(earliest),
            presentation_not_before: None,
            preferred_present: MonotonicTimestampNs::new(earliest),
            service_deadline: None,
            shortest_interval: Duration::from_millis(6),
            longest_interval: Some(Duration::from_millis(20)),
        },
    );
    let mut job = test_job(80_102);
    job.reservation = FramePresentationReservation::Variable(
        VariablePresentationReservation::try_new(opportunity,PresentationTargetReason::ReactiveDouble).unwrap()
            .with_overlap_origin().with_overlap_context(Some(VrrOverlapContext {
                owner_root: 7,
                owner_generation: Some((1,1)),
                output_generation:1,admitted_at:MonotonicTimestampNs::new(queued),
                expires_at: MonotonicTimestampNs::new(queued+2_000_000_000),
            }))
    );
    job.presentation_timing = KmsPresentationTiming::variable(earliest);
    job.queued_at = MonotonicTimestampNs::new(queued);
    // Owner A -> B -> A, still a different generation. Deterministic even
    // if the test process is preempted while the worker is starting.
    epoch.store(3,Ordering::Release);
    reserve_for_test(&handle,job.kind).enqueue(job).unwrap();
    let events=wait_for_fence_event(&handle,80_102,|event| matches!(event,
        KmsWorkerEvent::ValidationBaseInvalidated { reason:super::thread::ValidationBaseInvalidationReason::SpeculativeContextChanged,.. }));
    assert!(!events.iter().any(|event| matches!(event,KmsWorkerEvent::Submitted {..})));
    assert_eq!(handle.metrics_snapshot().jobs_submitted,0);
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn post_dequeue_worker_delay_remains_dispatch_tail_evidence() {
    let executor = Arc::new(WorkerPacingTestExecutor {
        reject_test_only: false,
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let now_ns = monotonic_now_ns_for_test();
    let planned_worker_wake_at = now_ns.saturating_add(50_000_000);
    let mut job = binding_test_job(7_012);
    set_fixed_window(&mut job, test_submit_window(planned_worker_wake_at, 0));
    job.queued_at = MonotonicTimestampNs::new(now_ns);

    let dequeue_pause = handle.pause_after_dequeue_for_test();
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    dequeue_pause.wait_until_selected();
    assert_eq!(handle.queue_depth(), 0);
    wait_until_monotonic_ns(planned_worker_wake_at);
    dequeue_pause.release();

    wait_for_fence_event(
        &handle,
        7_012,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 7_012),
    );
    let timing = handle.metrics_snapshot().timing;
    assert!(timing.dispatch_deadline_overrun_ns > 0);
    assert_eq!(timing.dispatch_tail_guard_increases, 1);

    handle
        .ack_pageflip(test_job(7_012).token, test_job(7_012).transaction_id, 1)
        .unwrap();
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn reactive_double_overrun_does_not_train_or_decay_dispatch_tail_guard() {
    let executor = Arc::new(WorkerPacingTestExecutor {
        reject_test_only: false,
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let now_ns = monotonic_now_ns_for_test();
    let binding_wake_at = now_ns.saturating_add(50_000_000);
    let mut binding_miss = binding_test_job(7_013);
    set_fixed_window(&mut binding_miss, test_submit_window(binding_wake_at, 0));
    let binding_identity = binding_miss.identity();
    let binding_pause = handle.pause_after_dequeue_for_test();
    reserve_for_test(&handle, binding_miss.kind)
        .enqueue(binding_miss)
        .unwrap();
    binding_pause.wait_until_selected();
    wait_until_monotonic_ns(binding_wake_at);
    binding_pause.release();
    wait_for_fence_event(
        &handle,
        7_013,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 7_013),
    );
    let binding_timing = handle.metrics_snapshot().timing;
    assert!(binding_timing.dispatch_tail_guard_ns > 0);
    handle
        .ack_pageflip(test_job(7_013).token, test_job(7_013).transaction_id, 1)
        .unwrap();

    let advisory_wake_at = monotonic_now_ns_for_test().saturating_add(50_000_000);
    let mut advisory_miss = test_job(7_014);
    advisory_miss.validation_base = KmsValidationBase::Predecessor(binding_identity);
    set_fixed_window(&mut advisory_miss, test_submit_window(advisory_wake_at, 0));
    let mut advisory_identity = advisory_miss.identity();
    let advisory_pause = handle.pause_after_dequeue_for_test();
    reserve_for_test(&handle, advisory_miss.kind)
        .enqueue(advisory_miss)
        .unwrap();
    advisory_pause.wait_until_selected();
    wait_until_monotonic_ns(advisory_wake_at);
    advisory_pause.release();
    wait_for_fence_event(
        &handle,
        7_014,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 7_014),
    );
    let advisory_overrun_timing = handle.metrics_snapshot().timing;
    assert!(advisory_overrun_timing.dispatch_deadline_overrun_ns > 0);
    assert_eq!(
        advisory_overrun_timing.dispatch_tail_guard_ns,
        binding_timing.dispatch_tail_guard_ns
    );
    assert_eq!(
        advisory_overrun_timing.dispatch_tail_guard_increases,
        binding_timing.dispatch_tail_guard_increases
    );
    handle
        .ack_pageflip(test_job(7_014).token, test_job(7_014).transaction_id, 1)
        .unwrap();

    for token in 7_015..=7_046 {
        let mut clean_advisory = test_job(token);
        clean_advisory.validation_base = KmsValidationBase::Predecessor(advisory_identity);
        set_fixed_window(
            &mut clean_advisory,
            test_submit_window(
                monotonic_now_ns_for_test().saturating_add(1_000_000_000),
                1_000_000_000,
            ),
        );
        advisory_identity = clean_advisory.identity();
        reserve_for_test(&handle, clean_advisory.kind)
            .enqueue(clean_advisory)
            .unwrap();
        wait_for_fence_event(
            &handle,
            token,
            |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == token),
        );
        handle
            .ack_pageflip(test_job(token).token, test_job(token).transaction_id, 1)
            .unwrap();
    }

    let after_advisory_clean_timing = handle.metrics_snapshot().timing;
    assert_eq!(
        after_advisory_clean_timing.dispatch_tail_guard_ns,
        binding_timing.dispatch_tail_guard_ns
    );
    assert_eq!(
        after_advisory_clean_timing.dispatch_tail_guard_decays,
        binding_timing.dispatch_tail_guard_decays
    );
    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn worker_payload_preserves_exact_pacing_ticket_through_submit_event() {
    let executor = Arc::new(WorkerPacingTestExecutor {
        reject_test_only: false,
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let mut pacing = NativeFramePacing::from_env();
    pacing.queue_visual(1, 1);
    let ticket = pacing
        .reserve_worker_submission(false)
        .unwrap()
        .expect("worker pacing ticket");

    let mut job = test_job(7_001);
    job.pacing_ticket = Some(ticket);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(
        &handle,
        7_001,
        |event| matches!(event, KmsWorkerEvent::Submitted { ownership } if ownership.job.token.get() == 7_001),
    );
    let ownership = events
        .into_iter()
        .find_map(|event| match event {
            KmsWorkerEvent::Submitted { ownership } => Some(ownership),
            _ => None,
        })
        .expect("submitted worker ownership");

    assert_eq!(ownership.job.pacing_ticket, Some(ticket));
    pacing
        .note_worker_submit_exact(
            ownership.job.pacing_ticket,
            41,
            3,
            NativeOutputPacingMode::ReactiveDouble,
        )
        .unwrap();
    assert_eq!(pacing.pending, Some(ticket.frame_id()));
    assert!(pacing.reserve_worker_submission(false).unwrap().is_none());

    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn shutdown_admission_waits_for_inflight_publication_after_submit_returns() {
    let executor = Arc::new(ScriptedExecutor {
        outcomes: Mutex::new(VecDeque::from([Ok(())])),
        submitted: Mutex::new(Vec::new()),
    });
    let handle = Arc::new(KmsCommitWorkerHandle::start(executor).unwrap());
    let post_submit = handle.pause_after_submit_for_test();
    let job = test_job(44);
    let transaction_id = job.transaction_id;
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    post_submit.wait_until_selected();
    let submit_gate_available = handle.submit_gate_available_for_test();
    if submit_gate_available {
        post_submit.release();
    }
    assert!(
        !submit_gate_available,
        "submit gate must remain held until the successful submission is published inflight"
    );

    let (started_sender, started_receiver) = std::sync::mpsc::channel();
    let (done_sender, done_receiver) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let handle = Arc::clone(&handle);
        scope.spawn(move || {
            started_sender.send(()).unwrap();
            done_sender
                .send(handle.begin_shutdown_quiesce().unwrap())
                .unwrap();
        });
        started_receiver.recv().unwrap();
        post_submit.release();
        let snapshot = done_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("shutdown should complete after in-flight publication");
        assert!(snapshot.queued_job.is_none());
        assert_eq!(
            snapshot.inflight.map(|inflight| inflight.token.get()),
            Some(44)
        );
        assert_eq!(
            snapshot.inflight.map(|inflight| inflight.transaction_id),
            Some(transaction_id)
        );
    });

    wait_for_inflight(&handle);
    handle
        .ack_pageflip(test_job(44).token, transaction_id, 1)
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn worker_rejection_cancels_old_ticket_without_touching_same_logical_successor() {
    let executor = Arc::new(WorkerPacingTestExecutor {
        reject_test_only: true,
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    let mut pacing = NativeFramePacing::from_env();
    pacing.queue_visual(1, 1);
    let logical_frame = pacing.active.expect("normal predecessor");
    let predecessor_ticket = pacing
        .reserve_worker_submission(false)
        .unwrap()
        .expect("predecessor ticket");
    pacing
        .note_render_started(NativeOutputPacingMode::PredictiveTriple, true)
        .unwrap();
    let successor_attempt = pacing
        .active_predictive_attempt_id()
        .expect("successor attempt");
    let physical = pacing_test_physical_identity(7_002);
    pacing.bind_predictive_o1(physical).unwrap();
    pacing.note_render_ready();
    pacing.note_ready_frame(2, true);

    let mut job = test_job(7_003);
    job.kind = AtomicCommitKind::DirectPrimary {
        transaction_id: job.transaction_id,
        direct_token: job.token,
        framebuffer_id: 42,
    };
    job.test_policy.primary = KmsTestOnlyPolicy::Required;
    job.pacing_ticket = Some(predecessor_ticket);
    reserve_for_test(&handle, job.kind).enqueue(job).unwrap();
    let events = wait_for_fence_event(
        &handle,
        7_003,
        |event| matches!(event, KmsWorkerEvent::TestRejected { job, .. } if job.token.get() == 7_003),
    );
    let rejected_job = events
        .into_iter()
        .find_map(|event| match event {
            KmsWorkerEvent::TestRejected { job, .. } => Some(job),
            _ => None,
        })
        .expect("rejected worker job");

    assert_eq!(rejected_job.pacing_ticket, Some(predecessor_ticket));
    assert!(pacing.cancel_worker_submission(rejected_job.pacing_ticket));
    assert_eq!(pacing.ready, Some(logical_frame));
    assert_eq!(
        pacing.ready_predictive_attempt_id(),
        Some(successor_attempt)
    );
    assert_eq!(
        pacing.ready_physical_key(),
        Some(OutputFrameKey::from(&physical))
    );

    let successor_ticket = pacing
        .reserve_worker_submission(true)
        .unwrap()
        .expect("successor ticket");
    assert!(pacing.cancel_worker_submission(Some(successor_ticket)));
    assert!(pacing.reserve_worker_submission(true).unwrap().is_none());

    handle.request_quiesce();
    handle.join().unwrap();
}

// Parks the worker in its planned-submit deadline sleep: a variable job whose
// earliest submit is far in the future, then waits until the queue is drained
// so the worker has dequeued it and entered the sleep.
fn enqueue_far_deadline_variable_job(handle: &KmsCommitWorkerHandle, token: u64) {
    let queued_at = monotonic_now_ns_for_test();
    let earliest_submit_ns = queued_at.saturating_add(10_000_000_000);
    let opportunity = PresentationOpportunity::new(
        oblivion_one::native::buffering::PresentationOpportunityId::new(1, token),
        PresentationTiming::VrrWindow {
            anchor: MonotonicTimestampNs::new(queued_at),
            earliest_present: MonotonicTimestampNs::new(earliest_submit_ns + 5_000_000),
            presentation_not_before: None,
            preferred_present: MonotonicTimestampNs::new(earliest_submit_ns + 8_000_000),
            service_deadline: None,
            shortest_interval: Duration::from_millis(6),
            longest_interval: Some(Duration::from_millis(20)),
        },
    );
    let mut job = test_job(token);
    job.reservation = FramePresentationReservation::Variable(
        VariablePresentationReservation::try_new(
            opportunity,
            PresentationTargetReason::CommitTiming,
        )
        .expect("test opportunity is variable refresh"),
    );
    job.presentation_timing = KmsPresentationTiming::variable(earliest_submit_ns);
    job.queued_at = MonotonicTimestampNs::new(queued_at);
    reserve_for_test(handle, job.kind).enqueue(job).unwrap();
    for _ in 0..5_000 {
        if handle.queue_depth() == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(handle.queue_depth(), 0, "worker dequeued the deadline job");
    // Give the worker a moment to pass from dequeue into the deadline sleep.
    std::thread::sleep(Duration::from_millis(50));
}

#[test]
fn quiesce_interrupts_worker_deadline_sleep_promptly() {
    let executor = Arc::new(WorkerPacingTestExecutor {
        reject_test_only: false,
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    enqueue_far_deadline_variable_job(&handle, 81_000);

    let quiesce_started = Instant::now();
    handle.request_quiesce();
    handle.join().unwrap();
    // The submit deadline is ~10 s away; a lifecycle exit must not wait for it.
    assert!(
        quiesce_started.elapsed() < Duration::from_secs(5),
        "quiesce waited for the planned submit deadline: {:?}",
        quiesce_started.elapsed()
    );
    assert_eq!(
        handle.metrics_snapshot().deadline_wait_spurious_wakeups,
        0,
        "quiesce is a lifecycle exit, not a spurious deadline wakeup"
    );
}

#[test]
fn cursor_sidecar_offers_do_not_wake_worker_deadline_sleep() {
    let executor = Arc::new(WorkerPacingTestExecutor {
        reject_test_only: false,
    });
    let handle = KmsCommitWorkerHandle::start(executor).unwrap();
    enqueue_far_deadline_variable_job(&handle, 82_000);
    let before = handle.metrics_snapshot().deadline_wait_spurious_wakeups;

    for id in 1..=64 {
        let mut sidecar = test_sidecar(
            &test_job(82_100 + id),
            900 + id,
            CursorSidecarCoupling::Independent,
        );
        loop {
            match handle.offer_cursor_sidecar(sidecar) {
                Ok(_) => break,
                Err(error)
                    if error.reason == super::KmsWorkerAdmissionError::AdmissionContention =>
                {
                    sidecar = *error.sidecar;
                    std::thread::yield_now();
                }
                Err(error) => panic!("sidecar offer failed: {:?}", error.reason),
            }
        }
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        handle.metrics_snapshot().deadline_wait_spurious_wakeups - before,
        0,
        "cursor sidecar offers woke the worker's deadline sleep"
    );
    assert_eq!(handle.metrics_snapshot().jobs_submitted, 0);

    handle.request_quiesce();
    handle.join().unwrap();
}

#[test]
fn immediate_held_commits_wake_when_eligible_and_cursor_keeps_late_latch() {
    let window = KmsSubmitWindow::try_new(100_000_000, 90_000_000, 400_000, 500_000).unwrap();
    let timing = KmsPresentationTiming::Fixed(window);

    for class in [KmsServiceClass::Primary, KmsServiceClass::DirectScanout] {
        assert_eq!(
            held_wake_at_with(&timing, class, true),
            window.worker_wake_at_ns()
        );
        assert_eq!(
            held_wake_at_with(&timing, class, false),
            window.earliest_submit_ns()
        );
    }
    assert_eq!(
        held_wake_at_with(&timing, KmsServiceClass::CursorPlaneDelta, false),
        window.worker_wake_at_ns()
    );
}
