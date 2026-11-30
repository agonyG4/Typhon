use super::*;

#[test]
fn deferred_vrr_binding_preserves_exact_ready_owner_and_blocks_early_kms() {
    exercise_deferred_vrr_binding(false, false);
}

#[test]
fn deferred_vrr_worker_finishes_after_predecessor_and_binds_same_owner() {
    exercise_deferred_vrr_binding(true, true);
}

#[test]
fn deferred_vrr_worker_finishes_before_predecessor_and_waits_unbound() {
    exercise_deferred_vrr_binding(false, true);
}

#[test]
fn worker_transport_preserves_variable_ownership_without_fixed_metadata() {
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
    let fixed_target = test_target(2, 2, PresentationTargetReason::Normal);
    let opportunity = oblivion_one::native::buffering::PresentationOpportunity::new(
        fixed_target.physical_opportunity().id(),
        oblivion_one::native::presentation_timing::PresentationTiming::VrrWindow {
            anchor: MonotonicTimestampNs::new(1),
            earliest_present: MonotonicTimestampNs::new(2),
            presentation_not_before: None,
            preferred_present: MonotonicTimestampNs::new(3),
            service_deadline: None,
            shortest_interval: std::time::Duration::from_millis(6),
            longest_interval: Some(std::time::Duration::from_millis(20)),
        },
    );
    let variable_reservation =
        crate::native_output::presentation::transaction::VariablePresentationReservation::try_new(
            opportunity,
            PresentationTargetReason::ReactiveDouble,
        )
        .expect("VRR opportunity creates variable reservation");
    let reservation = FramePresentationReservation::Variable(variable_reservation);
    let slot = swapchain
        .acquire_render_slot_for_reservation(1, reservation)
        .expect("render slot owns its Variable reservation");
    assert_eq!(swapchain.rendering_reservation(), Some(reservation));
    swapchain
        .validate_invariants()
        .expect("Variable rendering owner preserves swapchain invariants");
    let mut frame = test_frame(&swapchain, slot, fixed_target);
    frame.reservation = reservation;
    frame.presentation_timing = KmsPresentationTiming::variable(2);

    let timing = frame.presentation_timing;
    swapchain
        .finish_render_owned(frame)
        .expect("matching Variable reservation and KMS timing become ready");
    assert_eq!(swapchain.ready_identity().unwrap().reservation, reservation);
    assert_eq!(swapchain.ready_presentation_timing(), Some(timing));
    assert_eq!(swapchain.ready_submit_window(), None);

    let token = PageFlipToken::new(77).expect("worker token");
    let _input_fence = swapchain
        .take_ready_for_worker(token, MonotonicTimestampNs::new(4))
        .expect("ready Variable frame enters worker queue");
    let queued = swapchain.worker_queued_identity().expect("queued identity");
    assert_eq!(queued.frame.reservation, reservation);
    assert_eq!(swapchain.latest_future_fixed_target().unwrap(), None);
    swapchain
        .promote_worker_queued(
            token,
            None,
            MonotonicTimestampNs::new(5),
            MonotonicTimestampNs::new(6),
        )
        .expect("worker submission promotes exact Variable owner to pending");
    assert_eq!(
        swapchain.pending_identity().unwrap().frame.reservation,
        reservation
    );
    let completed = swapchain
        .complete_pageflip(token, 1)
        .expect("matching Variable pageflip completes");
    assert_eq!(completed.frame.reservation, reservation);
    assert_eq!(completed.frame.presentation_timing, timing);
    assert_eq!(
        completed.worker_queued_at,
        Some(MonotonicTimestampNs::new(4))
    );
}

#[test]
fn synchronous_transport_preserves_variable_ownership_without_fixed_deadlines() {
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
    let target = test_target(2, 2, PresentationTargetReason::ReactiveDouble);
    let mut frame = test_frame(&swapchain, slot, target);
    let opportunity = oblivion_one::native::buffering::PresentationOpportunity::new(
        target.physical_opportunity().id(),
        oblivion_one::native::presentation_timing::PresentationTiming::VrrWindow {
            anchor: MonotonicTimestampNs::new(1),
            earliest_present: MonotonicTimestampNs::new(2),
            presentation_not_before: None,
            preferred_present: MonotonicTimestampNs::new(3),
            service_deadline: None,
            shortest_interval: std::time::Duration::from_millis(6),
            longest_interval: None,
        },
    );
    frame.reservation = FramePresentationReservation::Variable(
        crate::native_output::presentation::transaction::VariablePresentationReservation::try_new(
            opportunity,
            PresentationTargetReason::ReactiveDouble,
        )
        .expect("VRR opportunity creates variable reservation"),
    );
    frame.presentation_timing = KmsPresentationTiming::variable(2);
    let reservation = frame.reservation;

    swapchain
        .finish_render_owned(frame)
        .expect("matching Variable reservation and KMS timing become ready");
    let ready = swapchain.take_ready_for_submission().expect("ready frame");
    swapchain
        .submission_succeeded(
            ready,
            PageFlipToken::new(78).expect("pageflip token"),
            None,
            MonotonicTimestampNs::new(4),
            MonotonicTimestampNs::new(5),
        )
        .expect("sync submit accepts Variable timing without a fixed window");
    let completed = swapchain
        .complete_pageflip(PageFlipToken::new(78).unwrap(), 1)
        .expect("matching synchronous Variable pageflip completes");
    assert_eq!(completed.frame.reservation, reservation);
    assert_eq!(
        completed.frame.presentation_timing,
        KmsPresentationTiming::variable(2)
    );
    assert_eq!(completed.worker_queued_at, None);
}
