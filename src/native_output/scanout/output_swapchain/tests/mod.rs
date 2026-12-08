
use super::*;
use crate::native_output::presentation::plane::{
    FrozenCursorTestPolicy, FrozenPrimaryCursorPresentation, PresentedCursorDelivery,
};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};

fn test_render_fence() -> NativeRenderFence {
    let mut pipe = [-1; 2];
    assert_eq!(
        unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
        0
    );
    unsafe { libc::close(pipe[1]) };
    NativeRenderFence::from_submission_fd(unsafe { OwnedFd::from_raw_fd(pipe[0]) })
}

#[test]
fn worker_fence_hint_does_not_consume_ready_fence_on_expiry_or_unsupported_driver() {
    use oblivion_one::native::sync_file::SyncFileDeadlineHint;
    let mut swap = AtomicOutputSwapchain::from_presented_slots(
        explicit_slot_set(),
        OutputSlotId::new(0).unwrap(),
        1,
    )
    .unwrap();
    let target = test_target(1, 100, PresentationTargetReason::Normal);
    let slot = swap
        .acquire_render_slot_for_reservation(1, FramePresentationReservation::Fixed(target))
        .unwrap();
    let frame = test_frame(&swap, slot, target);
    swap.finish_render_owned(frame).unwrap();
    let fd = swap.ready_render_fence_fd().unwrap();
    assert_eq!(swap.hint_ready_worker_fence(100).unwrap(), None);
    // Test fences are pipes, so the real sync-file ioctl returns ENOTTY.
    assert_eq!(
        swap.hint_ready_worker_fence(1).unwrap(),
        Some(SyncFileDeadlineHint::Unsupported)
    );
    assert_eq!(swap.ready_render_fence_fd(), Some(fd));
    let (submission, _) = swap
        .take_ready_for_worker(
            PageFlipToken::new(31).unwrap(),
            MonotonicTimestampNs::new(2),
        )
        .unwrap();
    assert!(fd_is_open(submission.as_raw_fd()));
}

fn fd_is_open(fd: i32) -> bool {
    (unsafe { libc::fcntl(fd, libc::F_GETFD) }) >= 0
}

fn explicit_slot_set() -> OutputSlotSet {
    OutputSlotSet::new([
        OutputSlotId::new(0).expect("slot 0"),
        OutputSlotId::new(1).expect("slot 1"),
        OutputSlotId::new(2).expect("slot 2"),
    ])
    .expect("three-slot output pool")
}

fn exercise_deferred_vrr_binding(predecessor_first: bool, worker: bool) {
    use crate::native_output::presentation::ledger::{
        OutputTransactionLedger, OutputTransactionStateKind,
    };
    use crate::native_output::presentation::transaction::{
        OutputTransaction, VariablePresentationReservation,
    };
    use oblivion_one::native::buffering::PresentationOpportunity;
    use oblivion_one::native::presentation_deadline::PresentationDeadlinePlanner;
    use oblivion_one::native::vrr_window::{
        VrrOverlapAdmission, VrrOverlapIntent, VrrOverlapPredecessor, VrrWindowPlanInput,
        VrrWindowPlanner,
    };
    use std::time::Duration;
    let interval = Duration::from_nanos(6_060_606);
    let mut clock = PresentationDeadlinePlanner::new(interval);
    clock.note_presented(now(1_000_000_000));
    let slots = OutputSlotSet::new([
        OutputSlotId::new(0).unwrap(),
        OutputSlotId::new(1).unwrap(),
        OutputSlotId::new(2).unwrap(),
    ])
    .unwrap();
    let mut swap =
        AtomicOutputSwapchain::from_presented_slots(slots, OutputSlotId::new(0).unwrap(), 1)
            .unwrap();
    let opportunity = PresentationOpportunity::new(
        clock.next_variable_opportunity_id().unwrap(),
        VrrWindowPlanner::plan(VrrWindowPlanInput {
            anchor: now(1_000_000_000),
            now: now(1_001_000_000),
            not_before: None,
            shortest_interval: interval,
            longest_interval: None,
        })
        .unwrap(),
    );
    let reservation = FramePresentationReservation::Variable(
        VariablePresentationReservation::try_new(
            opportunity,
            PresentationTargetReason::ReactiveDouble,
        )
        .unwrap(),
    );
    let slot = swap
        .acquire_render_slot_for_reservation(1, reservation)
        .unwrap();
    let mut a = test_frame(
        &swap,
        slot,
        test_target(1, 1, PresentationTargetReason::Normal),
    );
    a.reservation = reservation;
    a.presentation_timing = KmsPresentationTiming::variable(1);
    swap.finish_render_owned(a).unwrap();
    let token = PageFlipToken::new(30).unwrap();
    swap.submit_ready(token, None).unwrap();
    let pending = swap.pending_identity().unwrap();
    let predecessor = VrrOverlapPredecessor {
        output: pending.frame.output_id,
        output_generation: 1,
        transaction: NonZeroU64::new(pending.frame.transaction_id.get()).unwrap(),
        token,
        opportunity: opportunity.id(),
    };
    let admission = VrrOverlapAdmission {
        confirmed_adaptive_sync: true,
        predecessor_is_variable_composited: true,
        worker_transport_healthy: true,
        triple_slots_available: true,
        new_owner_content: true,
        no_prepared_primary: true,
        no_queued_commit: true,
        no_interactive_or_timed_work: true,
        stable_owner_interval: Some(interval),
    };
    let intent =
        VrrOverlapIntent::prepare(predecessor, now(1_003_000_000), interval, None, admission)
            .unwrap()
            .with_owner_context(77)
            .unwrap();
    let deferred = FramePresentationReservation::DeferredVrr(intent);
    let wrong = VrrOverlapIntent::prepare(
        VrrOverlapPredecessor {
            token: PageFlipToken::new(99).unwrap(),
            ..predecessor
        },
        now(1_003_000_000),
        interval,
        None,
        admission,
    )
    .unwrap();
    assert!(
        swap.acquire_render_slot_for_reservation(
            2,
            FramePresentationReservation::DeferredVrr(wrong)
        )
        .is_err()
    );
    assert!(
        swap.acquire_render_slot_for_reservation(1, deferred)
            .is_err()
    );
    let slot = swap
        .acquire_render_slot_for_reservation(2, deferred)
        .unwrap();
    let mut b = test_frame(
        &swap,
        slot,
        test_target(2, 2, PresentationTargetReason::Normal),
    );
    b.reservation = deferred;
    b.presentation_timing = KmsPresentationTiming::variable(1_004_000_000);
    let mut pacing = crate::native_output::pacing::NativeFramePacing::from_env();
    pacing.enable_for_test();
    pacing.queue_visual(1_003_000_000, b.render_generation);
    pacing
        .note_render_started(NativeOutputPacingMode::ReactiveDouble, false)
        .unwrap();
    if worker {
        pacing.mark_render_worker_dispatched().unwrap();
    }
    let actual = now(1_007_000_000);
    if predecessor_first {
        let physical = clock.prepare_variable_presented(actual).unwrap();
        complete_physical_predecessor(&mut swap, token, physical.claim());
        clock.commit_presented(physical);
        swap.validate_invariants().unwrap();
    }
    let completed_at = if predecessor_first {
        now(1_008_000_000)
    } else {
        now(1_004_000_000)
    };
    b.rendered_at = completed_at;
    swap.finish_render_owned(b).unwrap();
    let before = swap.ready_identity().unwrap();
    let mut ledger = OutputTransactionLedger::new_for_output(before.output_id);
    let transaction = OutputTransaction::composited_deferred_vrr(
        before.output_id,
        before.transaction_id,
        1,
        now(1_003_000_000),
        intent,
        oblivion_one::compositor::DrmContentType::Graphics,
        before.frame_id,
        before.render_generation,
        before.pool_generation,
        before.slot,
        before.framebuffer_id.get(),
        None,
        before.protocol_batch_id,
        None,
    )
    .unwrap();
    ledger.insert(transaction).unwrap();
    assert!(
        ledger
            .mark_ready(before.transaction_id, now(1_004_000_000))
            .is_err()
    );
    assert!(
        ledger
            .mark_queued(before.transaction_id, 1, now(1_004_000_000))
            .is_err()
    );
    assert!(
        ledger
            .mark_submitted(
                before.transaction_id,
                PageFlipToken::new(31).unwrap(),
                now(1_004_000_000)
            )
            .is_err()
    );
    ledger
        .mark_ready_unbound(before.transaction_id, completed_at)
        .unwrap();
    pacing.bind_physical_output_frame(before).unwrap();
    if worker {
        pacing
            .finish_render_worker_with_ready_frame(completed_at.get(), true)
            .unwrap();
    } else {
        pacing.note_ready_frame(completed_at.get(), true);
    }
    let mut scheduler = oblivion_one::native::scheduler::NativeFrameScheduler::new(165, 0);
    if worker {
        scheduler.note_untimed_ready_frame();
    } else {
        scheduler.note_ready_frame(None);
    }
    assert!(
        swap.take_ready_for_worker(PageFlipToken::new(31).unwrap(), now(1_004_000_000))
            .is_err()
    );
    if !predecessor_first {
        assert!(
            !swap
                .bind_ready_deferred_vrr(
                    &mut ledger,
                    &mut pacing,
                    &scheduler,
                    1,
                    &clock,
                    completed_at,
                    true,
                )
                .unwrap()
        );
        let physical = clock.prepare_variable_presented(actual).unwrap();
        complete_physical_predecessor(&mut swap, token, physical.claim());
        clock.commit_presented(physical);
    }
    let binding_at = actual.max(completed_at);
    let expired = now(intent.context().unwrap().expires_at.get() + 1);
    assert!(swap.bind_ready_deferred_vrr(
        &mut ledger, &mut pacing, &scheduler, 1, &clock, expired, true
    ).is_err());
    assert_eq!(swap.ready_identity(), Some(before));
    assert!(pacing.validate_physical_ready_owner(before));
    // An intervening cursor/physical opportunity cannot be silently
    // turned into a different successor, even for a late worker result.
    let mut overtaken_clock = clock;
    let later = now(1_014_000_000);
    let intervening = overtaken_clock.prepare_variable_presented(later).unwrap();
    overtaken_clock.commit_presented(intervening);
    assert!(
        swap.bind_ready_deferred_vrr(
            &mut ledger,
            &mut pacing,
            &scheduler,
            1,
            &overtaken_clock,
            later,
            true,
        )
        .is_err()
    );
    assert_eq!(swap.ready_identity(), Some(before));
    assert!(pacing.validate_physical_ready_owner(before));
    assert!(
        swap.bind_ready_deferred_vrr(
            &mut ledger,
            &mut pacing,
            &scheduler,
            1,
            &clock,
            binding_at,
            false
        )
        .is_err()
    );
    assert_eq!(swap.ready_identity(), Some(before));
    let scheduler_without_ready =
        oblivion_one::native::scheduler::NativeFrameScheduler::new(165, 0);
    assert!(
        swap.bind_ready_deferred_vrr(
            &mut ledger,
            &mut pacing,
            &scheduler_without_ready,
            1,
            &clock,
            binding_at,
            true
        )
        .is_err()
    );
    assert_eq!(swap.ready_identity(), Some(before));
    assert!(pacing.validate_physical_ready_owner(before));
    assert_eq!(
        ledger
            .transaction(before.transaction_id)
            .unwrap()
            .state()
            .kind(),
        OutputTransactionStateKind::ReadyUnbound
    );
    assert!(
        swap.bind_ready_deferred_vrr(
            &mut ledger,
            &mut pacing,
            &scheduler,
            1,
            &clock,
            binding_at,
            true
        )
        .unwrap()
    );
    let after = swap.ready_identity().unwrap();
    assert!(pacing.validate_physical_ready_owner(after));
    assert!(!pacing.validate_physical_ready_owner(before));
    assert_eq!(pacing.predictive_o1_active_entries_for_test(), 0);
    assert!(
        after
            .reservation
            .variable()
            .unwrap()
            .prepared_with_overlap()
    );
    assert_eq!(after.reservation.variable().unwrap().overlap_context(), intent.context());
    assert_eq!(after.transaction_id, before.transaction_id);
    assert_eq!(after.slot, before.slot);
    assert_eq!(after.protocol_batch_id, before.protocol_batch_id);
    assert_eq!(
        after.reservation.physical_opportunity_id(),
        clock.next_variable_opportunity_id()
    );
    assert_eq!(
        ledger
            .transaction(after.transaction_id)
            .unwrap()
            .descriptor()
            .reservation(),
        after.reservation
    );
    assert_eq!(
        ledger
            .transaction(after.transaction_id)
            .unwrap()
            .state()
            .kind(),
        OutputTransactionStateKind::Ready
    );
    assert_eq!(swap.ready_submit_window(), None);
    swap.validate_invariants().unwrap();
    assert!(
        swap.take_ready_for_worker(PageFlipToken::new(31).unwrap(), binding_at)
            .is_ok()
    );
}

fn test_target(
    sequence: u64,
    presentation_time: u64,
    reason: PresentationTargetReason,
) -> PresentationTarget {
    let presentation_time = MonotonicTimestampNs::new(presentation_time);
    PresentationTarget {
        sequence,
        presentation_time,
        submit_not_before: presentation_time,
        render_start_deadline: presentation_time,
        refresh_interval: std::time::Duration::from_nanos(10),
        reason,
        clock_generation: 1,
        estimated: false,
        predicted_unreachable: false,
        physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
            sequence,
            presentation_time,
            clock_generation: 1,
        },
        selection_evidence: Default::default(),
    }
}

fn test_frame(
    swapchain: &AtomicOutputSwapchain,
    slot: OutputSlotId,
    target: PresentationTarget,
) -> RenderedOutputFrame {
    let frame_id = swapchain.next_frame_id();
    let now = MonotonicTimestampNs::new(frame_id);
    static NEXT_BATCH: AtomicU64 = AtomicU64::new(1);
    let batch_id = CompositorFrameBatchId::new(
        std::num::NonZeroU64::new(NEXT_BATCH.fetch_add(1, Ordering::Relaxed))
            .expect("test batch ID is nonzero"),
    );
    RenderedOutputFrame {
        overlay_plan: None,
        output_id: swapchain.output_id,
        id: frame_id,
        transaction_id: OutputTransactionId::new(
            std::num::NonZeroU64::new(frame_id).expect("test transaction ID is nonzero"),
        ),
        slot,
        framebuffer_id: FramebufferId::new(frame_id.try_into().expect("test framebuffer ID fits"))
            .expect("test framebuffer ID is nonzero"),
        render_generation: 1,
        pool_generation: 1,
        reservation: FramePresentationReservation::Fixed(target),
        presentation_timing: KmsPresentationTiming::Fixed(
            KmsSubmitWindow::try_new(
                target.presentation_time.get(),
                target.submit_not_before().get(),
                0,
                0,
            )
            .expect("test submit window"),
        ),
        render_fence: test_render_fence(),
        fence_timing_evidence: None,
        scene_commit: EglSceneFrameCommit::empty_for_test(),
        surface_damage: SurfaceDamagePresentation::default(),
        protocol_batch_id: batch_id,
        composite_started_at: now,
        rendered_at: now,
        deferred_o1_binding_timing: None,
        client_commit_ns: None,
        callback_reaction_ns: None,
        callback_admission_ns: None,
        callback_surface_id: None,
        hardware_cursor_surface_id: None,
        cpu_prepass_duration_ns: 0,
        cpu_encode_duration_ns: 0,
        frozen_cursor_plan: FrozenPrimaryCursorPlan {
            delivery: PresentedCursorDelivery::Hidden,
            primary_presentation: FrozenPrimaryCursorPresentation::Preserve,
            cursor_test_policy: FrozenCursorTestPolicy::Skip,
        },
        frozen_cursor_plane_owner: None,
        frozen_cursor_trace_reveal: None,
        o1_admission: None,
    }
}

fn predictive_test_target(sequence: u64, presentation_time: u64) -> PresentationTarget {
    let mut target = test_target(
        sequence,
        presentation_time,
        PresentationTargetReason::PredictedPressure,
    );
    target.refresh_interval = std::time::Duration::from_nanos(6_060_606);
    target.submit_not_before = MonotonicTimestampNs::new(presentation_time.saturating_sub(500_000));
    target.render_start_deadline = target.submit_not_before;
    target
}

fn test_deferred_frame(
    swapchain: &AtomicOutputSwapchain,
    slot: OutputSlotId,
    predicted_target: PresentationTarget,
    predecessor: O1PredecessorAnchor,
) -> RenderedOutputFrame {
    let intent =
        O1PrepareIntent::from_target(predicted_target, swapchain.pool_generation(), predecessor);
    let mut frame = test_frame(swapchain, slot, predicted_target);
    frame.reservation = FramePresentationReservation::DeferredO1(intent);
    frame
}

fn complete_physical_predecessor(
    swapchain: &mut AtomicOutputSwapchain,
    token: PageFlipToken,
    claim: PrimaryRefreshClaim,
) {
    swapchain
        .complete_pageflip(token, 1)
        .expect("predecessor pageflip");
    swapchain
        .note_physical_primary_presentation(claim)
        .expect("predecessor physical claim");
}

fn swapchain_with_submitted_claim(
    claim: PrimaryRefreshClaim,
) -> (AtomicOutputSwapchain, PageFlipToken) {
    let mut predecessor = test_target(
        claim.sequence,
        claim.presentation_time.get(),
        PresentationTargetReason::PredictedPressure,
    );
    predecessor.physical_claim = claim;
    swapchain_with_submitted_target(predecessor)
}

fn swapchain_with_submitted_target(
    predecessor: PresentationTarget,
) -> (AtomicOutputSwapchain, PageFlipToken) {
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
    let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
    swapchain
        .finish_render_owned(test_frame(&swapchain, predecessor_slot, predecessor))
        .expect("predecessor ready");
    let token = PageFlipToken::new(30).expect("predecessor token");
    swapchain
        .submit_ready(token, None)
        .expect("predecessor submits");
    (swapchain, token)
}

const fn now(value: u64) -> MonotonicTimestampNs {
    MonotonicTimestampNs::new(value)
}

mod deferred_o1;
mod ownership;
mod physical_claims;
mod recovery;
mod variable_presentation;

#[test]
fn split_primary_admission_requires_lease_and_blocks_successor_until_worker_acceptance() {
    use crate::egl_renderer::primary_coverage::PrimaryCoverage;
    use crate::native_output::kms_worker::KmsOverlayUpdate;
    use crate::native_output::scanout::{FrozenOverlayPlan, OverlayPlaneLease, KmsBufferOwners, test_direct_primary_framebuffer};
    use oblivion_one::native::kms::AtomicPlaneGeometry;
    let mut swap = AtomicOutputSwapchain::from_presented_slots(explicit_slot_set(),OutputSlotId::new(0).unwrap(),1).unwrap();
    let target = test_target(1,100,PresentationTargetReason::Normal);
    let slot = swap.acquire_render_slot_for_reservation(1,FramePresentationReservation::Fixed(target)).unwrap();
    let geometry = AtomicPlaneGeometry::window_at(10,10,20,20).unwrap();
    let (fb, buffer, cleanup) = test_direct_primary_framebuffer(70);
    let live = std::sync::Arc::new(AtomicU64::new(0));
    let overlay = KmsOverlayUpdate::Attach {
        framebuffer: FramebufferId::new(70).unwrap(), geometry,
        lease: OverlayPlaneLease::new(8,1,geometry,buffer,fb,live.clone(),&KmsBufferOwners::default()),
    };
    let coverage = PrimaryCoverage::split(100,100,&overlay.kms_updates().unwrap()).unwrap();
    let mut frame = test_frame(&swap,slot,target);
    frame.scene_commit = frame.scene_commit.with_primary_coverage_for_test(coverage.clone());
    assert!(swap.finish_render_owned(frame).is_err());
    let mut frame = test_frame(&swap,slot,target);
    frame.scene_commit = frame.scene_commit.with_primary_coverage_for_test(coverage);
    let identity = OutputFrameIdentitySnapshot::from(&frame);
    frame.overlay_plan = Some(FrozenOverlayPlan::required_for_test(identity,overlay));
    swap.finish_render_owned(frame).unwrap();
    assert!(swap.take_ready_for_submission().is_err());
    let token = PageFlipToken::new(31).unwrap();
    let (fence,mut cursor) = swap.take_ready_for_worker(token,MonotonicTimestampNs::new(2)).unwrap();
    assert!(!swap.render_target_available_for_limit(2));
    assert!(swap.acquire_render_slot_for_limit(2).is_err());
    assert!(swap.take_worker_queued_overlay_plan(PageFlipToken::new(32).unwrap()).is_none());
    let required = swap.take_worker_queued_overlay_plan(token).unwrap();
    let mut fence = Some(fence);
    assert!(swap.return_worker_queued_for_replan(token,&mut fence,&mut cursor).unwrap());
    assert!(swap.take_ready_for_worker(token,MonotonicTimestampNs::new(3)).is_err());
    assert!(swap.suspend_abandon_ready().unwrap());
    assert!(swap.recover_suspended_frames_if_signaled(drop).unwrap());
    assert!(swap.render_target_available_for_limit(2));
    assert_eq!(live.load(Ordering::Acquire),1);
    drop(required);
    assert_eq!(live.load(Ordering::Acquire),0);
    assert_eq!(cleanup.load(Ordering::Acquire),1);
}
