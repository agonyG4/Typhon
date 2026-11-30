use super::*;

#[test]
fn worker_pacing_submit_records_pending_only_after_success() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);

    assert!(pacing.pending.is_none());
    pacing.note_worker_submit(41, 3, false, NativeOutputPacingMode::ReactiveDouble);
    assert!(pacing.pending.is_some());
}

#[test]
fn worker_submit_settles_reserved_frame_after_active_becomes_ready() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let reserved = pacing
        .reserve_worker_submission(false)
        .expect("worker reservation should be available");

    pacing.note_ready_frame(2, true);
    assert_eq!(
        ticket_frame_id(pacing.worker_reservation),
        reserved.map(WorkerPacingTicket::frame_id)
    );

    pacing
        .note_worker_submit_exact(reserved, 41, 3, NativeOutputPacingMode::PredictiveTriple)
        .expect("the immutable worker reservation should settle once");
    assert!(pacing.ready.is_none());
    assert_eq!(pacing.pending, reserved.map(WorkerPacingTicket::frame_id));
}

#[test]
fn worker_success_does_not_clear_same_logical_id_predictive_successor() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let predecessor = pacing.active.expect("normal predecessor");
    let predecessor_reservation = pacing
        .reserve_worker_submission(false)
        .expect("predecessor worker reservation")
        .expect("predecessor ticket");

    pacing
        .note_render_started(NativeOutputPacingMode::PredictiveTriple, true)
        .expect("same-logical-ID predictive successor");
    let successor_attempt = pacing
        .active_predictive_attempt
        .expect("successor predictive attempt");
    let successor_physical = predictive_physical_identity(5_263, 2);
    pacing
        .bind_predictive_o1(successor_physical)
        .expect("bind successor physical frame");
    pacing.note_render_ready();
    pacing.note_ready_frame(2, true);

    assert_eq!(pacing.ready, Some(predecessor));
    assert_eq!(pacing.ready_predictive_attempt, Some(successor_attempt));
    assert_eq!(
        pacing.ready_physical_key,
        Some(OutputFrameKey::from(&successor_physical))
    );

    pacing
        .note_worker_submit_exact(
            Some(predecessor_reservation),
            41,
            3,
            NativeOutputPacingMode::PredictiveTriple,
        )
        .expect("predecessor worker success");

    assert_eq!(pacing.pending, Some(predecessor));
    assert!(pacing.pending_predictive_attempt.is_none());
    assert_eq!(pacing.ready, Some(predecessor));
    assert_eq!(pacing.ready_predictive_attempt, Some(successor_attempt));
    assert_eq!(
        pacing.ready_physical_key,
        Some(OutputFrameKey::from(&successor_physical))
    );

    pacing.note_pageflip_exact(None, 4, 3, 41, 6_060);
    let successor_reservation = pacing
        .reserve_worker_submission(true)
        .expect("successor worker reservation")
        .expect("successor ticket");
    pacing
        .note_worker_submit_exact(
            Some(successor_reservation),
            42,
            5,
            NativeOutputPacingMode::PredictiveTriple,
        )
        .expect("successor worker success");
    pacing.note_pageflip_exact(Some(successor_physical), 6, 5, 42, 6_060);

    assert_eq!(pacing.predictive_o1_presented, 1);
    assert_eq!(pacing.predictive_o1_invalid_stage_transitions, 0);
    assert_eq!(pacing.predictive_o1_lifecycle.active_entries(), 0);
}

#[test]
fn worker_cancel_does_not_clear_same_logical_id_predictive_successor() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let predecessor = pacing.active.expect("normal predecessor");
    let predecessor_reservation = pacing
        .reserve_worker_submission(false)
        .expect("predecessor worker reservation")
        .expect("predecessor frame ID");

    pacing
        .note_render_started(NativeOutputPacingMode::PredictiveTriple, true)
        .expect("same-logical-ID predictive successor");
    let successor_attempt = pacing
        .active_predictive_attempt
        .expect("successor predictive attempt");
    let successor_physical = predictive_physical_identity(5_263, 2);
    pacing
        .bind_predictive_o1(successor_physical)
        .expect("bind successor physical frame");
    pacing.note_render_ready();
    pacing.note_ready_frame(2, true);

    assert!(pacing.cancel_worker_submission(Some(predecessor_reservation)));

    assert_eq!(pacing.ready, Some(predecessor));
    assert_eq!(pacing.ready_predictive_attempt, Some(successor_attempt));
    assert_eq!(
        pacing.ready_physical_key,
        Some(OutputFrameKey::from(&successor_physical))
    );
    assert_eq!(pacing.predictive_o1_lifecycle.active_entries(), 1);
}

#[test]
fn queued_successor_before_old_worker_cancel_preserves_render_identity() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let predecessor = pacing.active.expect("predecessor visual");
    let predecessor_ticket = pacing
        .reserve_worker_submission(false)
        .expect("predecessor worker reservation")
        .expect("predecessor worker ticket");

    // New visual work arrives while the immutable predecessor ticket is
    // still queued, before a successor render starts.
    pacing.queue_visual(2, 2);
    assert_eq!(pacing.active, Some(predecessor));
    assert!(!pacing.active_worker_owned());
    assert!(pacing.worker_reservation_present());

    assert!(pacing.cancel_worker_submission(Some(predecessor_ticket)));
    assert_eq!(pacing.active, Some(predecessor));
    assert!(!pacing.worker_reservation_present());
    pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
    pacing
        .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
        .expect("queued successor can begin RenderAhead");
}

#[test]
fn strict_predictive_attempt_rejects_deliberately_broken_ownership() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.cancel_unsubmitted_render();
    pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
    assert_eq!(
        pacing.begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true),
        Err("Predictive O1 render started without an active frame")
    );
}

#[test]
fn reactive_render_attempt_requires_a_real_active_owner() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.note_render_decision(NativeOutputPacingMode::ReactiveDouble, false);

    assert_eq!(
        pacing.begin_render_attempt(NativeOutputPacingMode::ReactiveDouble, false),
        Err("render attempt started without an active pacing owner")
    );
}

#[test]
fn render_worker_cancellation_and_new_demand_preserve_the_in_flight_owner() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let owner = pacing
        .active
        .expect("queued visual has a real pacing owner");
    pacing.note_render_decision(NativeOutputPacingMode::ReactiveDouble, false);
    pacing
        .begin_render_attempt(NativeOutputPacingMode::ReactiveDouble, false)
        .expect("the active frame owns this render attempt");
    pacing
        .mark_render_worker_dispatched()
        .expect("the asynchronous worker pins the active owner");

    pacing.queue_visual(2, 2);
    pacing.cancel_unsubmitted_render();
    assert_eq!(pacing.active, Some(owner));
    assert_eq!(pacing.render_worker_owner, Some(owner));

    let physical = predictive_physical_identity(901, 1);
    pacing
        .bind_physical_output_frame(physical)
        .expect("worker completion binds to the original active owner");
    pacing.note_render_ready();
    pacing
        .finish_render_worker_with_ready_frame(3, false)
        .expect("the bound physical frame receives the worker's pinned owner");

    assert_eq!(pacing.active, None);
    assert_eq!(pacing.ready, Some(owner));
    assert_eq!(pacing.ready_physical_identity, Some(physical));
    assert_eq!(pacing.render_worker_owner, None);
}

#[test]
fn render_worker_failure_releases_only_its_owner_before_cancellation() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let owner = pacing.active.expect("queued visual has an owner");
    pacing
        .begin_render_attempt(NativeOutputPacingMode::ReactiveDouble, false)
        .expect("render attempt starts");
    pacing
        .mark_render_worker_dispatched()
        .expect("worker owns the attempt");
    pacing.cancel_unsubmitted_render();
    assert_eq!(pacing.active, Some(owner));

    pacing
        .finish_render_worker_without_frame()
        .expect("failed worker result ends its exact attempt");
    pacing.cancel_unsubmitted_render();
    assert_eq!(pacing.active, None);
    assert!(!pacing.has_unsettled_output_frame_ownership());
}

#[test]
fn worker_cancel_settles_reserved_frame_after_active_becomes_ready() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let reserved = pacing
        .reserve_worker_submission(false)
        .expect("worker reservation should be available");

    pacing.note_ready_frame(2, false);
    assert!(pacing.cancel_worker_submission(reserved));
    assert!(pacing.active.is_none());
    assert!(pacing.ready.is_none());
    assert!(pacing.ready_waiting_started_ns.is_none());
}

#[test]
fn worker_replan_of_ready_origin_preserves_exact_ready_owner_without_terminal_failure() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    let physical_identity = predictive_physical_identity(71, 81);
    pacing.queue_visual(1, physical_identity.render_generation);
    pacing
        .note_render_started(NativeOutputPacingMode::PredictiveTriple, true)
        .expect("Predictive O1 render starts");
    pacing
        .bind_predictive_o1(physical_identity)
        .expect("Predictive O1 frame binds to physical identity");
    pacing.note_render_ready();
    pacing.note_ready_frame(2, false);
    let ticket = pacing
        .reserve_worker_submission(true)
        .expect("READY-origin worker reservation")
        .expect("READY-origin ticket");
    let stale_stage_events = pacing.predictive_o1_stale_stage_events;

    pacing
        .replan_worker_submission(ticket, physical_identity, 3)
        .expect("READY-origin worker reservation is released without losing READY");

    assert_eq!(pacing.ready, Some(ticket.frame_id()));
    assert_eq!(
        pacing.unsubmitted_physical_identity(),
        Some(physical_identity)
    );
    assert!(!pacing.worker_reservation_present());
    assert!(!pacing.ready_worker_submission_reserved());
    assert_eq!(pacing.predictive_o1_failed, 0);

    let retry = pacing
        .reserve_worker_submission(true)
        .expect("same READY frame can be reserved again")
        .expect("replacement worker ticket");
    assert_eq!(retry.physical_identity(), Some(physical_identity));
    assert_eq!(pacing.predictive_o1_failed, 0);
    assert_eq!(pacing.predictive_o1_invalid_stage_transitions, 0);
    assert_eq!(
        pacing.predictive_o1_stale_stage_events,
        stale_stage_events.saturating_add(1),
        "the repeated WorkerQueued stage is counted as a duplicate, not a failure"
    );
    pacing
        .note_worker_submit_exact(Some(retry), 42, 4, NativeOutputPacingMode::PredictiveTriple)
        .expect("replacement worker ticket reaches normal Submitted ownership");
    assert_eq!(pacing.predictive_o1_submitted, 1);
    assert_eq!(pacing.predictive_o1_failed, 0);
    assert_eq!(pacing.predictive_o1_invalid_stage_transitions, 0);
}

#[test]
fn worker_replan_of_active_origin_hands_exact_owner_to_ready() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    let physical_identity = predictive_physical_identity(72, 82);
    pacing.queue_visual(1, physical_identity.render_generation);
    pacing
        .note_render_started(NativeOutputPacingMode::ReactiveDouble, false)
        .expect("ACTIVE-origin render starts");
    pacing
        .bind_physical_output_frame(physical_identity)
        .expect("ACTIVE-origin frame binds to physical identity");
    let ticket = pacing
        .reserve_worker_submission(false)
        .expect("ACTIVE-origin worker reservation")
        .expect("ACTIVE-origin ticket");

    let wrong_identity = predictive_physical_identity(73, 82);
    assert!(
        pacing
            .validate_worker_submission_replan(ticket, wrong_identity)
            .is_err()
    );
    assert_eq!(pacing.worker_reservation, Some(ticket));
    assert_eq!(pacing.active_physical_identity(), Some(physical_identity));

    pacing
        .replan_worker_submission(ticket, physical_identity, 3)
        .expect("ACTIVE-origin worker owner transfers into READY");

    assert_eq!(pacing.active, None);
    assert_eq!(pacing.ready, Some(ticket.frame_id()));
    assert_eq!(pacing.active_physical_identity(), None);
    assert_eq!(
        pacing.unsubmitted_physical_identity(),
        Some(physical_identity)
    );
    assert!(!pacing.worker_reservation_present());
    assert!(!pacing.ready_worker_submission_reserved());
    let retry = pacing
        .reserve_worker_submission(true)
        .expect("replanned ACTIVE owner can receive a READY reservation")
        .expect("replacement READY ticket");
    assert_eq!(retry.physical_identity(), Some(physical_identity));
}

#[test]
fn stale_worker_reservation_cannot_settle_or_remove_newer_frame() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let stale = pacing
        .reserve_worker_submission(false)
        .expect("worker reservation should be available");
    assert!(pacing.cancel_worker_submission(stale));

    pacing.queue_visual(2, 2);
    let current = pacing.active;
    assert_ne!(stale.map(WorkerPacingTicket::frame_id), current);
    assert!(
        pacing
            .note_worker_submit_exact(stale, 41, 3, NativeOutputPacingMode::ReactiveDouble,)
            .is_err()
    );
    assert_eq!(pacing.active, current);
    assert!(pacing.pending.is_none());
}

#[test]
fn stale_worker_reservation_cannot_settle_same_logical_id_replacement() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.ids = NativeOutputFrameIdSequence::new(1);
    pacing.queue_visual(1, 1);
    let stale = pacing
        .reserve_worker_submission(false)
        .expect("first worker reservation should be available")
        .expect("first worker ticket");
    assert!(pacing.cancel_worker_submission(Some(stale)));

    pacing.ids = NativeOutputFrameIdSequence::new(stale.frame_id().get());
    pacing.queue_visual(2, 2);
    let current = pacing
        .reserve_worker_submission(false)
        .expect("replacement worker reservation should be available")
        .expect("replacement worker ticket");

    assert_eq!(stale.frame_id(), current.frame_id());
    assert_ne!(stale.reservation_id(), current.reservation_id());
    assert!(
        pacing
            .note_worker_submit_exact(Some(stale), 41, 3, NativeOutputPacingMode::ReactiveDouble,)
            .is_err()
    );
    assert_eq!(pacing.worker_reservation, Some(current));
    assert_eq!(pacing.active, Some(current.frame_id()));
    assert!(pacing.pending.is_none());

    assert!(pacing.cancel_worker_submission(Some(current)));
}

#[test]
fn stale_worker_completion_cannot_clear_newer_colliding_active_timing() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.ids = NativeOutputFrameIdSequence::new(1);
    pacing.queue_visual(1, 1);
    let stale = pacing
        .reserve_worker_submission(false)
        .expect("first worker reservation should be available")
        .expect("first worker ticket");

    pacing
        .note_render_started(NativeOutputPacingMode::ReactiveDouble, false)
        .expect("replacement render attempt");
    pacing.active_queued_frame_id = Some(stale.frame_id());
    pacing.active_queued_ns = Some(99);

    pacing
        .note_worker_submit_exact(Some(stale), 41, 3, NativeOutputPacingMode::ReactiveDouble)
        .expect("old worker result should become pending");

    assert_eq!(pacing.active_queued_frame_id, Some(stale.frame_id()));
    assert_eq!(pacing.active_queued_ns, Some(99));
    assert_eq!(pacing.pending, Some(stale.frame_id()));

    pacing.cancel_unsubmitted_render();
    assert!(pacing.abandon_pending_submission(41));
}

fn post_join_pacing_overlap() -> (
    NativeFramePacing,
    WorkerPacingTicket,
    PredictiveO1AttemptId,
    OutputFrameKey,
) {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let predecessor_ticket = pacing
        .reserve_worker_submission(false)
        .expect("predecessor worker reservation")
        .expect("predecessor worker ticket");

    pacing
        .note_render_started(NativeOutputPacingMode::PredictiveTriple, true)
        .expect("same-logical-ID predictive successor");
    let successor_attempt = pacing
        .active_predictive_attempt
        .expect("successor predictive attempt");
    let successor_physical = predictive_physical_identity(5_263, 2);
    let successor_key = OutputFrameKey::from(&successor_physical);
    pacing
        .bind_predictive_o1(successor_physical)
        .expect("bind successor physical frame");
    pacing.note_render_ready();
    pacing.note_ready_frame(2, true);

    (pacing, predecessor_ticket, successor_attempt, successor_key)
}

#[test]
fn post_join_returned_job_settles_exact_worker_ticket_and_preserves_successor() {
    let (mut pacing, predecessor_ticket, successor_attempt, successor_key) =
        post_join_pacing_overlap();

    crate::native_output::settle_returned_worker_pacing(&mut pacing, Some(predecessor_ticket))
        .expect("returned worker job settles its exact ticket");

    assert!(pacing.worker_reservation.is_none());
    assert_eq!(pacing.ready_predictive_attempt, Some(successor_attempt));
    assert_eq!(pacing.ready_physical_key, Some(successor_key));
    assert_eq!(pacing.predictive_o1_lifecycle.active_entries(), 1);
}

#[test]
fn post_join_submitted_job_abandons_exact_pending_ticket_and_preserves_successor() {
    let (mut pacing, predecessor_ticket, successor_attempt, successor_key) =
        post_join_pacing_overlap();

    crate::native_output::settle_submitted_worker_pacing(
        &mut pacing,
        Some(predecessor_ticket),
        41,
        3,
        NativeOutputPacingMode::PredictiveTriple,
    )
    .expect("submitted worker job settles and abandons its exact token");

    assert!(pacing.worker_reservation.is_none());
    assert!(pacing.pending.is_none());
    assert_eq!(pacing.ready_predictive_attempt, Some(successor_attempt));
    assert_eq!(pacing.ready_physical_key, Some(successor_key));
    assert_eq!(pacing.predictive_o1_lifecycle.active_entries(), 1);
}

#[test]
fn post_join_stale_worker_ticket_is_rejected_without_touching_collision_successor() {
    let (mut pacing, predecessor_ticket, successor_attempt, successor_key) =
        post_join_pacing_overlap();
    assert!(pacing.cancel_worker_submission(Some(predecessor_ticket)));
    let successor_ticket = pacing
        .reserve_worker_submission(true)
        .expect("successor worker reservation")
        .expect("successor worker ticket");

    assert!(
        crate::native_output::settle_returned_worker_pacing(&mut pacing, Some(predecessor_ticket),)
            .is_err()
    );
    assert_eq!(pacing.worker_reservation, Some(successor_ticket));
    assert_eq!(pacing.ready_predictive_attempt, Some(successor_attempt));
    assert_eq!(pacing.ready_physical_key, Some(successor_key));
    assert_eq!(pacing.predictive_o1_lifecycle.active_entries(), 1);
}

#[test]
fn uncertain_worker_submission_abandons_exact_ticket_and_preserves_successor() {
    let (mut pacing, predecessor_ticket, successor_attempt, successor_key) =
        post_join_pacing_overlap();

    assert!(pacing.abandon_worker_submission(Some(predecessor_ticket)));
    assert!(pacing.worker_reservation.is_none());
    assert_eq!(pacing.ready_predictive_attempt, Some(successor_attempt));
    assert_eq!(pacing.ready_physical_key, Some(successor_key));
    assert_eq!(pacing.predictive_o1_lifecycle.active_entries(), 1);
}

#[test]
fn worker_reservation_settles_exactly_once() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let reserved = pacing
        .reserve_worker_submission(false)
        .expect("worker reservation should be available");
    pacing
        .note_worker_submit_exact(reserved, 41, 2, NativeOutputPacingMode::ReactiveDouble)
        .unwrap();

    assert!(
        pacing
            .note_worker_submit_exact(reserved, 42, 3, NativeOutputPacingMode::ReactiveDouble,)
            .is_err()
    );
    assert_eq!(pacing.pending, reserved.map(WorkerPacingTicket::frame_id));
}

#[test]
fn unreserved_worker_submission_does_not_disturb_active_pacing() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let active = pacing.active;

    assert!(pacing.cancel_worker_submission(None));
    pacing
        .note_worker_submit_exact(None, 41, 2, NativeOutputPacingMode::ReactiveDouble)
        .expect("a compatibility job without a pacing reservation is valid");

    assert_eq!(pacing.active, active);
    assert!(pacing.ready.is_none());
    assert!(pacing.pending.is_none());
}

#[test]
fn rejected_worker_submission_clears_active_identity_and_ready_timing() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    let active = pacing.reserve_worker_submission(false).unwrap();
    assert!(pacing.cancel_worker_submission(active));
    assert!(pacing.active.is_none());
    assert!(pacing.active_queued_ns.is_none());

    pacing.queue_visual(2, 2);
    pacing.note_ready_frame(3, false);
    let ready = pacing.reserve_worker_submission(true).unwrap();
    assert!(pacing.cancel_worker_submission(ready));
    assert!(pacing.ready.is_none());
    assert!(pacing.ready_waiting_started_ns.is_none());
}

#[test]
fn rejected_worker_submission_does_not_leave_pending_presentation_state() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_worker_submit(41, 2, false, NativeOutputPacingMode::ReactiveDouble);
    assert!(pacing.pending.is_some());
    assert!(pacing.abandon_pending_submission(41));
    assert!(pacing.pending.is_none());
}

#[test]
fn ready_worker_submit_records_wait_duration_before_clearing_timing() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_ready_frame(1_000, false);
    let reserved = pacing.reserve_worker_submission(true).unwrap();

    pacing
        .note_worker_submit_exact(
            reserved,
            41,
            51_000,
            NativeOutputPacingMode::PredictiveTriple,
        )
        .unwrap();

    assert_eq!(pacing.ready_waiting_for_target.percentiles(), (50, 50, 50));
    assert!(pacing.ready_waiting_started_ns.is_none());
}
