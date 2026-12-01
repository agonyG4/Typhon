use super::*;

#[test]
fn suspend_worker_completion_proof_stays_owned_on_token_error() {
    let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
        OutputSlotSet::new([
            OutputSlotId::new(0).unwrap(),
            OutputSlotId::new(1).unwrap(),
            OutputSlotId::new(2).unwrap(),
        ])
        .unwrap(),
        OutputSlotId::new(0).unwrap(),
        1,
    )
    .unwrap();
    let slot = swapchain.acquire_render_slot().unwrap();
    swapchain
        .finish_render(slot, 1, test_render_fence())
        .unwrap();
    let token = PageFlipToken::new(2).unwrap();
    let (completion_fence, _) = swapchain
        .take_ready_for_worker(token, MonotonicTimestampNs::new(1))
        .unwrap();
    let raw_fd = completion_fence.as_raw_fd();
    let mut completion_fence = Some(completion_fence);

    assert!(
        swapchain
            .suspend_abandon_worker_queued_with_completion_fence(
                PageFlipToken::new(3).unwrap(),
                &mut completion_fence,
            )
            .is_err()
    );
    assert!(fd_is_open(raw_fd));
}

#[test]
fn returned_worker_input_fence_stays_owned_on_token_error() {
    let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
        OutputSlotSet::new([
            OutputSlotId::new(0).unwrap(),
            OutputSlotId::new(1).unwrap(),
            OutputSlotId::new(2).unwrap(),
        ])
        .unwrap(),
        OutputSlotId::new(0).unwrap(),
        1,
    )
    .unwrap();
    let slot = swapchain.acquire_render_slot().unwrap();
    swapchain
        .finish_render(slot, 1, test_render_fence())
        .unwrap();
    let token = PageFlipToken::new(4).unwrap();
    let (submission_fence, _) = swapchain
        .take_ready_for_worker(token, MonotonicTimestampNs::new(1))
        .unwrap();
    let raw_fd = submission_fence.as_raw_fd();
    let mut submission_fence = Some(submission_fence);

    assert!(
        swapchain
            .restore_worker_queued_submission_fence(
                PageFlipToken::new(5).unwrap(),
                &mut submission_fence,
            )
            .is_err()
    );
    assert!(fd_is_open(raw_fd));
}

#[test]
fn returned_worker_input_fence_stays_owned_when_queue_is_missing() {
    let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
        OutputSlotSet::new([
            OutputSlotId::new(0).unwrap(),
            OutputSlotId::new(1).unwrap(),
            OutputSlotId::new(2).unwrap(),
        ])
        .unwrap(),
        OutputSlotId::new(0).unwrap(),
        1,
    )
    .unwrap();
    let mut fence = test_render_fence();
    let submission_fence = fence.take_submission_fd().unwrap();
    let raw_fd = submission_fence.as_raw_fd();
    let mut submission_fence = Some(submission_fence);

    assert!(
        swapchain
            .restore_worker_queued_submission_fence(
                PageFlipToken::new(6).unwrap(),
                &mut submission_fence,
            )
            .is_err()
    );
    assert!(submission_fence.is_some());
    assert!(fd_is_open(raw_fd));
}

#[test]
fn suspend_worker_completion_proof_stays_owned_when_fatal_quarantine_blocks_suspend() {
    let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
        OutputSlotSet::new([
            OutputSlotId::new(0).unwrap(),
            OutputSlotId::new(1).unwrap(),
            OutputSlotId::new(2).unwrap(),
        ])
        .unwrap(),
        OutputSlotId::new(0).unwrap(),
        1,
    )
    .unwrap();
    let rendering_slot = swapchain.acquire_render_slot().unwrap();
    swapchain
        .quarantine_rendering(None, OutputQuarantineReason::AtomicSubmitFailure)
        .unwrap();
    assert_eq!(swapchain.quarantine_slot_id(), Some(rendering_slot));

    let mut fence = test_render_fence();
    let submission_fence = fence.take_submission_fd().unwrap();
    let raw_fd = submission_fence.as_raw_fd();
    let mut completion_fence = Some(submission_fence);
    assert!(
        swapchain
            .suspend_abandon_worker_queued_with_completion_fence(
                PageFlipToken::new(7).unwrap(),
                &mut completion_fence,
            )
            .is_err()
    );
    assert!(completion_fence.is_some());
    assert!(fd_is_open(raw_fd));
}

#[test]
fn render_fence_timing_evidence_survives_timing_fd_take() {
    let slots = OutputSlotSet::new([
        OutputSlotId::new(0).expect("slot 0"),
        OutputSlotId::new(1).expect("slot 1"),
        OutputSlotId::new(2).expect("slot 2"),
    ])
    .expect("test slots");
    let swapchain = AtomicOutputSwapchain::from_presented_slots(
        slots,
        OutputSlotId::new(0).expect("current slot"),
        1,
    )
    .expect("test swapchain");
    let slot = OutputSlotId::new(1).expect("test slot");
    let target = test_target(1, 10, PresentationTargetReason::ForcedValidation);
    let mut frame = test_frame(&swapchain, slot, target);

    let first = frame
        .take_unaccounted_fence_timing(MonotonicTimestampNs::new(20))
        .expect("sample timing")
        .expect("closed test pipe is observable");
    assert!(frame.render_fence.timing_fd().is_none());
    assert!(
        frame
            .take_unaccounted_fence_timing(MonotonicTimestampNs::new(25))
            .unwrap()
            .is_none()
    );

    let second = frame
        .sample_fence_timing(MonotonicTimestampNs::new(30))
        .expect("reuse timing evidence")
        .expect("retained timing evidence");
    assert_eq!(second.signaled_at, first.signaled_at);
    assert_eq!(second.quality, first.quality);
    assert!(second.render_sample_recorded);
}

#[test]
fn worker_suspend_retains_returned_submission_fence_when_timing_duplication_failed() {
    let slots = OutputSlotSet::new([
        OutputSlotId::new(0).expect("slot 0"),
        OutputSlotId::new(1).expect("slot 1"),
        OutputSlotId::new(2).expect("slot 2"),
    ])
    .expect("test slots");
    let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
        slots,
        OutputSlotId::new(0).expect("current slot"),
        1,
    )
    .expect("test swapchain");
    let slot = swapchain.acquire_render_slot().expect("render slot");
    let mut pipe = [-1; 2];
    assert_eq!(
        unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
        0
    );
    let mut frame = test_frame(
        &swapchain,
        slot,
        test_target(1, 10, PresentationTargetReason::ReactiveDouble),
    );
    frame.render_fence =
        NativeRenderFence::from_submission_fd(unsafe { OwnedFd::from_raw_fd(pipe[0]) });
    let writer = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
    let _ = frame.render_fence.take_timing_fd();
    assert!(frame.render_fence.timing_fd().is_none());
    swapchain
        .finish_render_owned(frame)
        .expect("frame becomes ready");

    let token = PageFlipToken::new(100).expect("worker token");
    let submission_fence = swapchain
        .take_ready_for_worker(token, now(1))
        .expect("frame enters worker queue")
        .0;
    let mut submission_fence = Some(submission_fence);
    swapchain
        .suspend_abandon_worker_queued_with_completion_fence(token, &mut submission_fence)
        .expect("worker frame is retained for suspend");
    assert!(submission_fence.is_none());

    assert!(
        !swapchain
            .suspended_fences_signaled()
            .expect("returned submission fence is the completion proof")
    );
    assert!(swapchain.acquire_render_slot().is_err());
    assert!(swapchain.suspended_fence_fd().unwrap().is_some());
    drop(writer);
    assert!(swapchain.suspended_fences_signaled().unwrap());
    assert!(swapchain.take_suspended_frame().is_some());
    swapchain
        .recover_suspended_slot(true)
        .expect("suspended frame is now safe to retire");
    assert!(swapchain.acquire_render_slot().is_ok());
}

#[test]
fn pending_kms_out_fence_proves_render_ownership_when_timing_fd_is_missing() {
    let slots = OutputSlotSet::new([
        OutputSlotId::new(0).expect("slot 0"),
        OutputSlotId::new(1).expect("slot 1"),
        OutputSlotId::new(2).expect("slot 2"),
    ])
    .expect("test slots");
    let mut swapchain = AtomicOutputSwapchain::from_presented_slots(
        slots,
        OutputSlotId::new(0).expect("current slot"),
        1,
    )
    .expect("test swapchain");
    let slot = swapchain.acquire_render_slot().expect("render slot");
    let mut frame = test_frame(
        &swapchain,
        slot,
        test_target(1, 10, PresentationTargetReason::ReactiveDouble),
    );
    let _ = frame.render_fence.take_timing_fd();
    let _ = frame
        .render_fence
        .take_submission_fd()
        .expect("test submission fence");
    let mut out_pipe = [-1; 2];
    assert_eq!(
        unsafe { libc::pipe2(out_pipe.as_mut_ptr(), libc::O_CLOEXEC) },
        0
    );
    let out_writer = unsafe { OwnedFd::from_raw_fd(out_pipe[1]) };
    swapchain
        .submission_succeeded(
            frame,
            PageFlipToken::new(102).expect("pageflip token"),
            Some(unsafe { OwnedFd::from_raw_fd(out_pipe[0]) }),
            now(1),
            now(2),
        )
        .expect("frame enters pending ownership");

    assert!(
        !swapchain
            .pending_fence_signaled()
            .expect("out-fence is a valid completion proof")
    );
    assert!(swapchain.pending_fence_fd().unwrap().is_some());
    drop(out_writer);
    assert!(swapchain.pending_fence_signaled().unwrap());
    assert!(swapchain.retire_pending_after_recovery().is_some());
}

#[test]
fn quarantined_successor_does_not_block_predecessor_pageflip_completion() {
    let predecessor_claim = PrimaryRefreshClaim {
        sequence: 2,
        presentation_time: MonotonicTimestampNs::new(20),
        clock_generation: 1,
    };
    let (mut swapchain, predecessor_token) = swapchain_with_submitted_claim(predecessor_claim);
    let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
    let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
    successor.physical_claim = PrimaryRefreshClaim {
        sequence: 3,
        presentation_time: MonotonicTimestampNs::new(30),
        clock_generation: 1,
    };
    swapchain
        .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
        .expect("successor ready");
    let successor_token = PageFlipToken::new(22).expect("successor token");
    swapchain
        .take_ready_for_worker(successor_token, now(1))
        .expect("successor worker queued");
    swapchain
        .suspend_abandon_worker_queued(successor_token)
        .expect("successor quarantined");

    swapchain
        .complete_pageflip(predecessor_token, 1)
        .expect("predecessor pageflip remains completable");
}
