use super::*;

#[test]
fn advisory_predecessor_claim_allows_reserved_o1_successor_at_swapchain_boundary() {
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
    let mut predecessor = test_target(4, 40, PresentationTargetReason::ReactiveDouble);
    predecessor.physical_claim = PrimaryRefreshClaim {
        sequence: 2,
        presentation_time: MonotonicTimestampNs::new(20),
        clock_generation: 1,
    };
    swapchain
        .finish_render_owned(test_frame(&swapchain, predecessor_slot, predecessor))
        .expect("predecessor becomes ready");
    swapchain
        .submit_ready(PageFlipToken::new(10).expect("predecessor token"), None)
        .expect("predecessor submits");

    let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
    let mut successor = test_target(3, 30, PresentationTargetReason::PredictedPressure);
    successor.physical_claim = PrimaryRefreshClaim {
        sequence: 3,
        presentation_time: MonotonicTimestampNs::new(30),
        clock_generation: 1,
    };

    swapchain
        .finish_render_owned(test_frame(&swapchain, successor_slot, successor))
        .expect("advisory metadata must not reject physical claim order");
    swapchain
        .validate_invariants()
        .expect("claim-ordered predecessor and successor");
}

#[test]
fn deferred_o1_binds_to_first_successor_after_one_interval_miss() {
    let predecessor_claim = PrimaryRefreshClaim {
        sequence: 1,
        presentation_time: MonotonicTimestampNs::new(6_060_606),
        clock_generation: 1,
    };
    let mut predecessor_target = predictive_test_target(1, 6_060_606);
    predecessor_target.physical_claim = predecessor_claim;
    let (mut swapchain, predecessor_token) = swapchain_with_submitted_target(predecessor_target);
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("pending predecessor anchor");
    let slot = swapchain
        .acquire_render_slot()
        .expect("deferred render slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 12_121_212),
            predecessor,
        ))
        .expect("deferred frame becomes ready");
    assert!(swapchain.ready_is_deferred_o1());

    complete_physical_predecessor(
        &mut swapchain,
        predecessor_token,
        PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(12_121_212),
            clock_generation: 1,
        },
    );
    let (transaction_id, target, submit_window, advanced_intervals) = swapchain
        .deferred_o1_binding_candidate(1, now(12_200_000))
        .expect("binding candidate lookup")
        .expect("deferred frame should bind");
    assert_eq!(target.physical_claim().sequence, 3);
    assert_eq!(advanced_intervals, 0);
    swapchain
        .commit_deferred_o1_binding(transaction_id, target, submit_window)
        .expect("deferred frame binds once");
    assert!(!swapchain.ready_is_deferred_o1());
    assert_eq!(
        swapchain.ready_identity().unwrap().fixed_target(),
        Some(target)
    );
    assert!(
        swapchain
            .commit_deferred_o1_binding(transaction_id, target, submit_window)
            .is_err()
    );
}

#[test]
fn deferred_o1_target_mutation_preserves_physical_frame_key() {
    let predecessor_target = predictive_test_target(1, 6_060_606);
    let (mut swapchain, predecessor_token) = swapchain_with_submitted_target(predecessor_target);
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("pending predecessor anchor");
    let slot = swapchain
        .acquire_render_slot()
        .expect("deferred render slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 12_121_212),
            predecessor,
        ))
        .expect("deferred frame becomes ready");

    let before_state = swapchain.ready_identity().expect("deferred ready state");
    let before_key = OutputFrameKey::from(&before_state);
    complete_physical_predecessor(
        &mut swapchain,
        predecessor_token,
        PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(12_121_212),
            clock_generation: 1,
        },
    );
    let (transaction_id, target, submit_window, _) = swapchain
        .deferred_o1_binding_candidate(1, now(12_200_000))
        .expect("binding candidate lookup")
        .expect("deferred frame should bind");
    swapchain
        .commit_deferred_o1_binding(transaction_id, target, submit_window)
        .expect("deferred frame binds");

    let after_state = swapchain.ready_identity().expect("bound ready state");
    assert_ne!(before_state, after_state);
    assert_eq!(before_key, OutputFrameKey::from(&after_state));
    assert_eq!(
        before_key,
        OutputFrameKey::from(swapchain.ready.as_ref().expect("bound ready frame"))
    );
}

#[test]
fn late_deferred_o1_binding_rebases_pacing_before_worker_reservation() {
    use crate::native_output::DeferredO1BindingResult;
    use crate::native_output::pacing::NativeFramePacing;
    use crate::native_output::presentation::ledger::{
        OutputTransactionLedger, OutputTransactionStateKind,
    };
    use crate::native_output::presentation::transaction::OutputTransaction;
    use crate::native_output::scanout::AtomicEglGbmScanout;
    use oblivion_one::native::scheduler::{NativeFrameScheduler, NativeOutputPacingMode};

    let predecessor_target = predictive_test_target(1, 6_060_606);
    let (mut swapchain, predecessor_token) = swapchain_with_submitted_target(predecessor_target);
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("pending predecessor anchor");
    let slot = swapchain
        .acquire_render_slot()
        .expect("deferred render slot");
    let deferred_frame = test_deferred_frame(
        &swapchain,
        slot,
        predictive_test_target(2, 12_121_212),
        predecessor,
    );
    let deferred_reservation = deferred_frame.reservation;
    swapchain
        .finish_render_owned(deferred_frame)
        .expect("successor B reaches READY while predecessor A is pending");
    let before = swapchain.ready_identity().expect("deferred READY B");
    assert_eq!(before.reservation, deferred_reservation);
    assert_eq!(
        swapchain.deferred_o1_binding_readiness(1),
        DeferredO1BindingReadiness::WaitingForPredecessor
    );
    assert_eq!(
        swapchain
            .ready
            .as_ref()
            .and_then(|frame| frame.deferred_o1_binding_timing),
        None,
        "waiting READY frames have no successful-bind evidence"
    );
    let FramePresentationReservation::DeferredO1(intent) = before.reservation else {
        panic!("successor B starts as DeferredO1");
    };

    let mut output_transactions = OutputTransactionLedger::new_for_output(before.output_id);
    output_transactions
        .insert(
            OutputTransaction::composited_deferred_o1(
                before.output_id,
                before.transaction_id,
                1,
                now(1),
                intent,
                NativeOutputPacingMode::PredictiveTriple,
                before.frame_id,
                before.render_generation,
                before.pool_generation,
                before.slot,
                before.framebuffer_id.get(),
                None,
                before.protocol_batch_id,
            )
            .expect("DeferredO1 transaction B"),
        )
        .expect("transaction B enters the ledger");
    output_transactions
        .mark_ready_unbound(before.transaction_id, now(2))
        .expect("transaction B reaches ReadyUnbound");
    let transaction_before = output_transactions
        .transaction(before.transaction_id)
        .expect("ReadyUnbound transaction B");
    assert_eq!(
        transaction_before.state().kind(),
        OutputTransactionStateKind::ReadyUnbound
    );
    assert_eq!(
        transaction_before.descriptor().reservation(),
        before.reservation
    );

    let mut frame_pacing = NativeFramePacing::from_env();
    frame_pacing.queue_visual(2, before.render_generation);
    frame_pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
    frame_pacing
        .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
        .expect("successor B creates one Predictive O1 attempt");
    frame_pacing
        .bind_predictive_o1(before)
        .expect("pacing binds B while DeferredO1");
    frame_pacing.note_render_ready();
    frame_pacing.note_ready_frame(3, true);
    frame_pacing.note_predictive_unbound_ready();
    let attempt = frame_pacing
        .ready_predictive_attempt_id()
        .expect("same Predictive O1 attempt remains live");
    assert_eq!(frame_pacing.unsubmitted_physical_identity(), Some(before));
    assert_eq!(
        frame_pacing.predictive_o1_physical_identity_for_test(attempt),
        Some(before),
        "the lifecycle keeps the current DeferredO1 metadata before binding"
    );
    assert_eq!(frame_pacing.worker_reservation_ticket(), None);
    let mut frame_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
    frame_scheduler.note_ready_frame(None);
    assert!(frame_scheduler.ready_frame_queued());
    assert_eq!(frame_scheduler.ready_target(), None);

    complete_physical_predecessor(
        &mut swapchain,
        predecessor_token,
        PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(12_121_212),
            clock_generation: 1,
        },
    );
    let compositor_receive_at = now(12_180_000);
    let mut missing_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
    assert!(
        AtomicEglGbmScanout::bind_ready_deferred_o1_on_swapchain(
            &mut swapchain,
            &mut output_transactions,
            &mut frame_pacing,
            &mut missing_scheduler,
            1,
            now(12_200_000),
            DeferredO1BindingOrigin::PredecessorPageflip,
            compositor_receive_at,
        )
        .is_err(),
        "late bind requires the existing scheduler READY owner"
    );
    assert_eq!(swapchain.ready_identity(), Some(before));
    assert_eq!(
        swapchain
            .ready
            .as_ref()
            .and_then(|frame| frame.deferred_o1_binding_timing),
        None,
        "failed binding preflight does not attach successful-bind evidence"
    );
    assert_eq!(frame_pacing.unsubmitted_physical_identity(), Some(before));
    assert_eq!(
        output_transactions
            .transaction(before.transaction_id)
            .unwrap()
            .state()
            .kind(),
        OutputTransactionStateKind::ReadyUnbound
    );
    assert!(!missing_scheduler.ready_frame_queued());
    assert_eq!(missing_scheduler.ready_target(), None);
    let advanced_intervals = match AtomicEglGbmScanout::bind_ready_deferred_o1_on_swapchain(
        &mut swapchain,
        &mut output_transactions,
        &mut frame_pacing,
        &mut frame_scheduler,
        1,
        now(12_200_000),
        DeferredO1BindingOrigin::PredecessorPageflip,
        compositor_receive_at,
    )
    .expect("production late-bind entry point succeeds after predecessor pageflip")
    {
        DeferredO1BindingResult::Bound { advanced_intervals } => advanced_intervals,
        result => panic!("expected production late bind, got {result:?}"),
    };
    let after = swapchain.ready_identity().expect("fixed READY B");
    let binding_timing = swapchain
        .ready
        .as_ref()
        .and_then(|frame| frame.deferred_o1_binding_timing)
        .expect("successful physical bind records timing evidence on READY frame");
    assert_eq!(
        binding_timing.origin,
        DeferredO1BindingOrigin::PredecessorPageflip
    );
    assert_eq!(binding_timing.authority_observed_at, compositor_receive_at);
    assert!(binding_timing.bound_committed_at.is_some());
    assert!(matches!(
        AtomicEglGbmScanout::bind_ready_deferred_o1_on_swapchain(
            &mut swapchain,
            &mut output_transactions,
            &mut frame_pacing,
            &mut frame_scheduler,
            1,
            now(12_210_000),
            DeferredO1BindingOrigin::PredecessorPageflip,
            compositor_receive_at,
        )
        .expect("already bound READY frame is not rebound"),
        DeferredO1BindingResult::NotReady
    ));
    assert_eq!(
        swapchain
            .ready
            .as_ref()
            .and_then(|frame| frame.deferred_o1_binding_timing),
        Some(binding_timing),
        "NotReady does not replace successful binding evidence"
    );
    assert!(matches!(
        after.reservation,
        FramePresentationReservation::Fixed(_)
    ));
    let FramePresentationReservation::Fixed(bound_target) = after.reservation else {
        unreachable!();
    };
    assert_eq!(
        frame_scheduler.ready_target(),
        Some(bound_target),
        "the scheduler READY owner follows the production target bind"
    );
    assert_eq!(
        output_transactions
            .transaction(after.transaction_id)
            .expect("transaction B after binding")
            .descriptor()
            .reservation(),
        after.reservation
    );
    assert_eq!(
        frame_pacing.unsubmitted_physical_identity(),
        Some(after),
        "pacing metadata follows the production late bind"
    );
    assert_eq!(OutputFrameKey::from(&before), OutputFrameKey::from(&after));
    let mut wrong_key = after;
    wrong_key.frame_id = wrong_key.frame_id.saturating_add(1);
    assert!(
        frame_pacing
            .prepare_unsubmitted_physical_metadata_rebase(before, wrong_key, advanced_intervals)
            .is_err()
    );
    assert!(
        frame_pacing
            .prepare_unsubmitted_physical_metadata_rebase(after, after, advanced_intervals)
            .is_err(),
        "a non-Deferred source cannot be rebound"
    );
    let mut wrong_lane = before;
    let FramePresentationReservation::DeferredO1(mut wrong_intent) = wrong_lane.reservation else {
        unreachable!();
    };
    wrong_intent.predicted_sequence = wrong_intent.predicted_sequence.saturating_add(1);
    wrong_lane.reservation = FramePresentationReservation::DeferredO1(wrong_intent);
    assert_eq!(
        OutputFrameKey::from(&wrong_lane),
        OutputFrameKey::from(&before)
    );
    assert!(
        frame_pacing
            .prepare_unsubmitted_physical_metadata_rebase(wrong_lane, after, advanced_intervals,)
            .is_err(),
        "the live READY lane must match the exact DeferredO1 snapshot"
    );
    let mut other_frame_pacing = NativeFramePacing::from_env();
    let mut other_frame = before;
    other_frame.frame_id = other_frame.frame_id.saturating_add(1);
    other_frame_pacing.queue_visual(3, other_frame.render_generation);
    other_frame_pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
    other_frame_pacing
        .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
        .expect("different frame has its own Predictive O1 attempt");
    other_frame_pacing
        .bind_predictive_o1(other_frame)
        .expect("different frame owns the pacing READY lane");
    other_frame_pacing.note_render_ready();
    other_frame_pacing.note_ready_frame(4, true);
    other_frame_pacing.note_predictive_unbound_ready();
    assert!(
        other_frame_pacing
            .prepare_unsubmitted_physical_metadata_rebase(before, after, advanced_intervals,)
            .is_err(),
        "pacing ownership of another physical frame cannot be rebased"
    );
    let key = OutputFrameKey::from(&before);
    assert_eq!(key, OutputFrameKey::from(&after));
    assert_eq!(before.frame_id, after.frame_id);
    assert_eq!(before.transaction_id, after.transaction_id);
    assert_eq!(before.protocol_batch_id, after.protocol_batch_id);
    assert_eq!(before.slot, after.slot);
    assert_eq!(before.framebuffer_id, after.framebuffer_id);
    assert_eq!(before.render_generation, after.render_generation);
    assert_eq!(before.pool_generation, after.pool_generation);
    assert!(matches!(
        after.reservation,
        FramePresentationReservation::Fixed(_)
    ));
    let transaction = output_transactions
        .transaction(after.transaction_id)
        .expect("Fixed transaction B");
    assert_eq!(
        transaction.state().kind(),
        OutputTransactionStateKind::Ready
    );
    assert_eq!(transaction.descriptor().reservation(), after.reservation);
    assert_eq!(frame_pacing.ready_predictive_attempt_id(), Some(attempt));
    assert_eq!(
        frame_pacing.predictive_o1_physical_identity_for_test(attempt),
        Some(after),
        "Predictive O1 lifecycle metadata follows the same rebase"
    );
    assert_eq!(frame_pacing.predictive_o1_active_entries_for_test(), 1);

    // Continue the exact late-bound frame through the production worker
    // queue transitions and validate the same role at reconfiguration.
    use crate::native_output::runtime::{
        AtomicCommitArbiter, AtomicCommitKind, NativeFrameSceneSnapshot, NativeSceneHistory,
        validate_reconfiguration_frame_ownership_for_swapchain,
        validate_reconfiguration_frame_ownership_for_swapchain_with_arbiter,
    };
    use crate::native_output::{NativeCursorDamageBounds, NativeSceneSnapshot};
    use oblivion_one::compositor::PresentationFrameSnapshot;
    use oblivion_one::native::OutputEpochId;
    use oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot;

    let output_id = after.output_id;
    let make_scene = |frame_id, render_generation| NativeFrameSceneSnapshot {
        output_id,
        frame_id,
        render_generation,
        scene: NativeSceneSnapshot::from_surfaces_with_scene_nodes(&[], &[], Vec::new(), &[]),
        cursor_damage: NativeCursorDamageBounds::default(),
        presentation: PresentationFrameSnapshot::empty_for_output(output_id),
        lifecycle: LifecycleFrameSnapshot::default(),
        canonical_scene_evidence: None,
        window_exit_evidence: Vec::new(),
    };
    let mut scene_history = NativeSceneHistory::new(make_scene(0, 0));
    assert!(scene_history.replace_ready(make_scene(after.frame_id, after.render_generation)));
    let mut pre_r17_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
    pre_r17_scheduler.note_ready_frame(None);
    let pre_r17_error = validate_reconfiguration_frame_ownership_for_swapchain(
        &swapchain,
        OutputEpochId::initial(),
        &scene_history,
        &frame_pacing,
        &pre_r17_scheduler,
        &output_transactions,
    )
    .expect_err("the pre-R1.7 scheduler metadata is stale after physical late binding");
    assert_eq!(
        pre_r17_error.to_string(),
        "unsubmitted READY disagrees with scheduler READY ownership"
    );
    // A render-worker READY makes no scheduler timing claim; it must not
    // be mistaken for the stale metadata above when output reconfigures.
    let mut worker_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
    worker_scheduler.note_untimed_ready_frame();
    validate_reconfiguration_frame_ownership_for_swapchain(
        &swapchain,
        OutputEpochId::initial(),
        &scene_history,
        &frame_pacing,
        &worker_scheduler,
        &output_transactions,
    )
    .expect("an untimed worker READY retires against its physical reservation");
    validate_reconfiguration_frame_ownership_for_swapchain(
        &swapchain,
        OutputEpochId::initial(),
        &scene_history,
        &frame_pacing,
        &frame_scheduler,
        &output_transactions,
    )
    .expect("strict READY validation accepts the atomic late-bound owners");
    let frozen_scene = scene_history
        .ready_snapshot_for_test()
        .expect("scene is frozen before worker admission")
        .clone();
    let FramePresentationReservation::Fixed(target) = after.reservation else {
        panic!("late binding produces a Fixed target");
    };
    assert_eq!(frame_scheduler.ready_target(), Some(target));
    let ticket = frame_pacing
        .reserve_worker_submission(true)
        .expect("worker pacing reservation succeeds")
        .expect("worker ticket for READY B");
    assert!(ticket.ready_submit());
    assert_eq!(ticket.physical_key(), Some(key));
    assert_eq!(
        ticket.physical_identity(),
        Some(after),
        "worker ticket must carry the Fixed snapshot created by late binding"
    );
    assert_eq!(
        ticket.physical_key(),
        Some(OutputFrameKey::from(&before)),
        "ticket keeps the stable key across the reservation metadata change"
    );
    assert!(
        frame_pacing
            .validate_worker_queued_physical_owner(ticket, before)
            .is_err(),
        "matching stable key does not excuse stale DeferredO1 ticket metadata"
    );

    let token = PageFlipToken::new(903).expect("worker token");
    let queued_at = now(12_300_000);
    output_transactions
        .mark_queued(after.transaction_id, 1, queued_at)
        .expect("transaction moves to Queued");
    let (worker_fence, mut cursor_owner) = swapchain
        .take_ready_for_worker(token, queued_at)
        .expect("Fixed physical READY moves to worker_queued");
    scene_history
        .queue_submission_or_error(token.get())
        .expect("the exact READY scene moves to submitted[token]");
    frame_scheduler.consume_ready_frame();
    let kind = AtomicCommitKind::CompositedPrimary {
        transaction_id: after.transaction_id,
        frame_id: after.frame_id,
        framebuffer_id: after.framebuffer_id.get(),
    };
    let mut arbiter = AtomicCommitArbiter::new();
    arbiter
        .reserve_worker_queued(token, 1, 7, kind, queued_at.get())
        .expect("Atomic arbiter owns the same worker token and transaction");
    assert_eq!(swapchain.ready_identity(), None);
    assert_eq!(
        swapchain
            .worker_queued_identity()
            .map(|queued| queued.frame),
        Some(after)
    );
    assert_eq!(
        swapchain
            .worker_queued
            .as_ref()
            .and_then(|queued| queued.frame.deferred_o1_binding_timing),
        Some(binding_timing)
    );
    assert_eq!(
        scene_history.submitted_identity(token.get()),
        Some((after.output_id, after.frame_id, after.render_generation))
    );
    assert!(!frame_scheduler.ready_frame_queued());
    validate_reconfiguration_frame_ownership_for_swapchain_with_arbiter(
        &swapchain,
        OutputEpochId::initial(),
        7,
        &scene_history,
        &frame_pacing,
        &frame_scheduler,
        &arbiter,
        &output_transactions,
    )
    .expect("Fixed worker ownership is valid but not quiescent");
    let boundary = crate::native_output::NativeOutputReconfigurationBoundary {
        worker_queued_next_owned: true,
        atomic_commit_arbiter_owned: true,
        presentation_transaction_owned: true,
        pacing_worker_reservation_owned: true,
        ..crate::native_output::NativeOutputReconfigurationBoundary::default()
    };
    assert!(!boundary.is_safe());
    assert!(!boundary.is_safe_to_retire_unsubmitted_ready_frame());
    assert_eq!(frame_pacing.worker_reservation_ticket(), Some(ticket));

    // A validation-base invalidation must return this exact late-bound
    // frame and frozen scene from WORKER_QUEUED to READY.
    use crate::native_output::runtime::{
        ExplicitWorkerReplanRequest, preflight_explicit_worker_replan,
        restore_explicit_worker_replan,
    };
    let mut submission_fence = Some(worker_fence);
    let replan = preflight_explicit_worker_replan(
        &swapchain,
        ExplicitWorkerReplanRequest {
            output_id: after.output_id,
            output_epoch: OutputEpochId::initial(),
            crtc_id: 7,
            transaction_id: after.transaction_id,
            token,
            kind,
            frame_id: after.frame_id,
            framebuffer_id: after.framebuffer_id.get(),
            reservation: after.reservation,
            queued_at,
            ready_submit: ticket.ready_submit(),
            pacing_ticket: Some(ticket),
            submission_fence_available: true,
        },
        &scene_history,
        &frame_pacing,
        &frame_scheduler,
        &arbiter,
        &output_transactions,
    )
    .expect("late-bound Fixed worker owner preflights for reversible replan");
    restore_explicit_worker_replan(
        replan,
        &mut swapchain,
        &mut submission_fence,
        &mut cursor_owner,
        &mut scene_history,
        &mut frame_pacing,
        &mut frame_scheduler,
        &mut arbiter,
        &mut output_transactions,
        queued_at.get(),
    )
    .expect("production replan restores every exact READY owner");
    assert_eq!(swapchain.ready_identity(), Some(after));
    assert_eq!(swapchain.worker_queued_identity(), None);
    assert_eq!(
        swapchain
            .ready
            .as_ref()
            .and_then(|frame| frame.deferred_o1_binding_timing),
        Some(binding_timing)
    );
    assert_eq!(scene_history.ready_snapshot_for_test(), Some(&frozen_scene));
    assert_eq!(scene_history.submitted_identity(token.get()), None);
    assert_eq!(frame_pacing.unsubmitted_physical_identity(), Some(after));
    assert_eq!(frame_pacing.worker_reservation_ticket(), None);
    assert_eq!(frame_pacing.ready_predictive_attempt_id(), Some(attempt));
    assert_eq!(
        frame_pacing.predictive_o1_physical_identity_for_test(attempt),
        Some(after)
    );
    assert_eq!(frame_pacing.predictive_o1_active_entries_for_test(), 1);
    assert!(frame_scheduler.ready_frame_queued());
    assert_eq!(arbiter.worker_queued_token(), None);
    assert_eq!(
        output_transactions
            .transaction(after.transaction_id)
            .expect("replanned transaction")
            .state()
            .kind(),
        OutputTransactionStateKind::Ready
    );
    validate_reconfiguration_frame_ownership_for_swapchain(
        &swapchain,
        OutputEpochId::initial(),
        &scene_history,
        &frame_pacing,
        &frame_scheduler,
        &output_transactions,
    )
    .expect("strict READY validation accepts the restored Fixed frame");
    assert!(submission_fence.is_none());
    assert_eq!(frame_pacing.predictive_o1_created, 1);
    assert_eq!(frame_pacing.predictive_o1_invalid_stage_transitions, 0);

    let pending_token = PageFlipToken::new(904).expect("pending frame token");
    let pending_queued_at = now(12_300_000);
    let (render_fence, cursor_owner) = swapchain
        .take_ready_for_worker(pending_token, pending_queued_at)
        .expect("the same fixed READY frame queues again after replan");
    drop(render_fence);
    drop(cursor_owner);
    assert_eq!(
        swapchain
            .worker_queued
            .as_ref()
            .and_then(|queued| queued.frame.deferred_o1_binding_timing),
        Some(binding_timing)
    );
    swapchain
        .promote_worker_queued(pending_token, None, now(12_400_000), now(12_500_000))
        .expect("worker success moves the exact frame to pending");
    assert_eq!(
        swapchain
            .pending
            .as_ref()
            .map(|pending| pending.frame.deferred_o1_binding_timing),
        Some(Some(binding_timing))
    );
    let completed = swapchain
        .complete_pageflip(pending_token, 1)
        .expect("the same physical frame completes pageflip");
    assert_eq!(OutputFrameKey::from(&completed.frame), key);
    assert_eq!(
        completed.frame.deferred_o1_binding_timing,
        Some(binding_timing)
    );
}
#[test]
fn deferred_o1_skips_an_already_impossible_successor() {
    let predecessor_target = predictive_test_target(1, 6_060_606);
    let (mut swapchain, predecessor_token) = swapchain_with_submitted_target(predecessor_target);
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("pending predecessor anchor");
    let slot = swapchain
        .acquire_render_slot()
        .expect("deferred render slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 12_121_212),
            predecessor,
        ))
        .expect("deferred frame becomes ready");
    complete_physical_predecessor(
        &mut swapchain,
        predecessor_token,
        PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(12_121_212),
            clock_generation: 1,
        },
    );

    let (_, target, _, advanced_intervals) = swapchain
        .deferred_o1_binding_candidate(1, now(18_200_000))
        .expect("binding candidate lookup")
        .expect("deferred frame should skip stale successor");
    assert_eq!(target.physical_claim().sequence, 4);
    assert_eq!(advanced_intervals, 1);
}

#[test]
fn deferred_o1_jumps_to_first_viable_successor_after_long_delay() {
    let interval = 6_060_606_u64;
    let predecessor_target = predictive_test_target(1, interval);
    let (mut swapchain, predecessor_token) = swapchain_with_submitted_target(predecessor_target);
    let predecessor = swapchain.deferred_o1_predecessor().unwrap();
    let slot = swapchain.acquire_render_slot().unwrap();
    let mut frame = test_deferred_frame(
        &swapchain,
        slot,
        predictive_test_target(2, 2 * interval),
        predecessor,
    );
    let guard = 200_000;
    frame.presentation_timing = KmsPresentationTiming::Fixed(
        KmsSubmitWindow::try_new(2 * interval, interval, 250_000, guard).unwrap(),
    );
    swapchain.finish_render_owned(frame).unwrap();
    complete_physical_predecessor(
        &mut swapchain,
        predecessor_token,
        PrimaryRefreshClaim {
            sequence: 1,
            presentation_time: now(interval),
            clock_generation: 1,
        },
    );

    for (sequence, offset) in [(2_u64, 0_u64), (2, 1), (1_000_002, 0), (1_000_002, 1)] {
        let bind_ns = sequence * interval - guard + offset;
        let (_, target, window, advanced) = swapchain
            .deferred_o1_binding_candidate(1, now(bind_ns))
            .unwrap()
            .unwrap();
        let expected = sequence + offset;
        assert_eq!(target.sequence, expected);
        assert_eq!(target.presentation_time.get(), expected * interval);
        assert_eq!(advanced, expected - 2);
        assert!(window.commit_complete_deadline_ns() >= bind_ns);
        if expected > 2 {
            assert!((expected - 1) * interval - guard < bind_ns);
        }
        assert_eq!(window.apply_guard_ns(), guard);
    }
    assert!(
        swapchain
            .deferred_o1_binding_candidate(1, now(u64::MAX))
            .is_err()
    );
}

#[test]
fn deferred_o1_survives_multi_refresh_predecessor_miss() {
    let predecessor_target = predictive_test_target(1, 6_060_606);
    let predecessor_claim = PrimaryRefreshClaim {
        sequence: 3,
        presentation_time: MonotonicTimestampNs::new(18_181_818),
        clock_generation: 1,
    };
    let (mut swapchain, predecessor_token) = swapchain_with_submitted_target(predecessor_target);
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("pending predecessor anchor");
    let slot = swapchain
        .acquire_render_slot()
        .expect("deferred render slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 12_121_212),
            predecessor,
        ))
        .expect("deferred frame becomes ready");

    complete_physical_predecessor(&mut swapchain, predecessor_token, predecessor_claim);
    let (_, target, _, advanced_intervals) = swapchain
        .deferred_o1_binding_candidate(1, now(18_200_000))
        .expect("binding candidate lookup")
        .expect("deferred frame should bind after a multi-refresh miss");
    assert_eq!(target.physical_claim().sequence, 4);
    assert_eq!(advanced_intervals, 0);
}

#[test]
fn deferred_o1_waits_for_live_pending_predecessor() {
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

    let first_slot = swapchain.acquire_render_slot().expect("first slot");
    swapchain
        .finish_render_owned(test_frame(
            &swapchain,
            first_slot,
            predictive_test_target(1, 6_060_606),
        ))
        .expect("first frame ready");
    let first_token = PageFlipToken::new(10).expect("first token");
    swapchain
        .submit_ready(first_token, None)
        .expect("first frame submits");
    complete_physical_predecessor(
        &mut swapchain,
        first_token,
        PrimaryRefreshClaim {
            sequence: 1,
            presentation_time: MonotonicTimestampNs::new(6_060_606),
            clock_generation: 1,
        },
    );

    let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
    swapchain
        .finish_render_owned(test_frame(
            &swapchain,
            predecessor_slot,
            predictive_test_target(2, 12_121_212),
        ))
        .expect("predecessor ready");
    let predecessor_token = PageFlipToken::new(11).expect("predecessor token");
    swapchain
        .submit_ready(predecessor_token, None)
        .expect("predecessor submits");
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("live pending predecessor");

    let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            successor_slot,
            predictive_test_target(3, 18_181_818),
            predecessor,
        ))
        .expect("successor becomes ready before predecessor pageflip");

    assert_eq!(swapchain.deferred_o1_binding_failure(1), None);
    assert_eq!(
        swapchain.deferred_o1_binding_readiness(1),
        DeferredO1BindingReadiness::WaitingForPredecessor
    );
    let ready_identity = swapchain
        .ready_identity()
        .expect("ready successor identity");
    for attempt in 0..3 {
        assert_eq!(
            swapchain.deferred_o1_binding_readiness(1),
            DeferredO1BindingReadiness::WaitingForPredecessor
        );
        assert_eq!(swapchain.deferred_o1_binding_failure(1), None);
        assert!(
            swapchain
                .deferred_o1_binding_candidate(1, now(18_000_000 + attempt))
                .expect("waiting candidate lookup")
                .is_none()
        );
        assert_eq!(swapchain.ready_identity(), Some(ready_identity));
    }
    assert!(swapchain.ready_is_deferred_o1());
    assert!(
        swapchain
            .ready_identity()
            .expect("ready successor")
            .reservation
            .is_deferred_o1()
    );
    assert!(
        swapchain
            .take_ready_for_worker(PageFlipToken::new(12).expect("worker token"), now(1))
            .is_err()
    );
    assert!(swapchain.take_ready_for_submission().is_err());
    assert!(
        swapchain
            .suspend_abandon_ready()
            .expect("waiting successor terminal settlement")
    );
    assert!(swapchain.ready_identity().is_none());
    assert_eq!(swapchain.quarantine_slot_id(), None);
    assert!(
        swapchain
            .take_suspended_frame()
            .expect("abandoned waiting successor")
            .is_deferred_o1()
    );
    swapchain
        .recover_suspended_slot(true)
        .expect("waiting successor suspend recovery");
    assert_eq!(swapchain.quarantine_slot_id(), None);
    assert_eq!(swapchain.pending_token(), Some(predecessor_token));
    assert_eq!(swapchain.worker_queued_token(), None);
}

#[test]
fn deferred_o1_waits_for_live_worker_queued_predecessor() {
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

    let first_slot = swapchain.acquire_render_slot().expect("first slot");
    swapchain
        .finish_render_owned(test_frame(
            &swapchain,
            first_slot,
            predictive_test_target(1, 6_060_606),
        ))
        .expect("first frame ready");
    let first_token = PageFlipToken::new(20).expect("first token");
    swapchain
        .submit_ready(first_token, None)
        .expect("first frame submits");
    complete_physical_predecessor(
        &mut swapchain,
        first_token,
        PrimaryRefreshClaim {
            sequence: 1,
            presentation_time: MonotonicTimestampNs::new(6_060_606),
            clock_generation: 1,
        },
    );

    let predecessor_slot = swapchain.acquire_render_slot().expect("predecessor slot");
    swapchain
        .finish_render_owned(test_frame(
            &swapchain,
            predecessor_slot,
            predictive_test_target(2, 12_121_212),
        ))
        .expect("predecessor ready");
    let predecessor_token = PageFlipToken::new(21).expect("predecessor token");
    swapchain
        .take_ready_for_worker(predecessor_token, now(12_000_000))
        .expect("predecessor enters worker queue");
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("live worker-queued predecessor");

    let successor_slot = swapchain.acquire_render_slot().expect("successor slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            successor_slot,
            predictive_test_target(3, 18_181_818),
            predecessor,
        ))
        .expect("successor becomes ready before worker promotion");

    assert_eq!(
        swapchain.deferred_o1_binding_readiness(1),
        DeferredO1BindingReadiness::WaitingForPredecessor
    );
    assert!(
        swapchain
            .deferred_o1_binding_candidate(1, now(18_000_000))
            .expect("waiting candidate lookup")
            .is_none()
    );
    assert!(swapchain.ready_is_deferred_o1());
    assert_eq!(swapchain.worker_queued_token(), Some(predecessor_token));
}

#[test]
fn deferred_o1_binds_when_predecessor_presents_before_render_completion() {
    use crate::native_output::DeferredO1BindingResult;
    use crate::native_output::pacing::NativeFramePacing;
    use crate::native_output::presentation::ledger::OutputTransactionLedger;
    use crate::native_output::presentation::transaction::OutputTransaction;
    use crate::native_output::scanout::AtomicEglGbmScanout;
    use oblivion_one::native::scheduler::{NativeFrameScheduler, NativeOutputPacingMode};

    let predecessor_claim = PrimaryRefreshClaim {
        sequence: 2,
        presentation_time: MonotonicTimestampNs::new(12_121_212),
        clock_generation: 1,
    };
    let (mut swapchain, predecessor_token) =
        swapchain_with_submitted_target(predictive_test_target(1, 6_060_606));
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("pending predecessor anchor");
    complete_physical_predecessor(&mut swapchain, predecessor_token, predecessor_claim);

    let slot = swapchain
        .acquire_render_slot()
        .expect("deferred render slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 12_121_212),
            predecessor,
        ))
        .expect("deferred render completes after predecessor pageflip");
    let before = swapchain.ready_identity().expect("deferred READY frame");
    let FramePresentationReservation::DeferredO1(intent) = before.reservation else {
        panic!("the frame remains Deferred O1 until the successful bind");
    };
    let mut output_transactions = OutputTransactionLedger::new_for_output(before.output_id);
    output_transactions
        .insert(
            OutputTransaction::composited_deferred_o1(
                before.output_id,
                before.transaction_id,
                1,
                now(1),
                intent,
                NativeOutputPacingMode::PredictiveTriple,
                before.frame_id,
                before.render_generation,
                before.pool_generation,
                before.slot,
                before.framebuffer_id.get(),
                None,
                before.protocol_batch_id,
            )
            .expect("Deferred O1 transaction"),
        )
        .expect("transaction enters ledger");
    output_transactions
        .mark_ready_unbound(before.transaction_id, now(2))
        .expect("transaction reaches ReadyUnbound");
    let mut frame_pacing = NativeFramePacing::from_env();
    frame_pacing.queue_visual(2, before.render_generation);
    frame_pacing.note_render_decision(NativeOutputPacingMode::PredictiveTriple, true);
    frame_pacing
        .begin_render_attempt(NativeOutputPacingMode::PredictiveTriple, true)
        .expect("render-completion O1 attempt");
    frame_pacing
        .bind_predictive_o1(before)
        .expect("pacing owns the exact deferred frame");
    frame_pacing.note_render_ready();
    frame_pacing.note_ready_frame(3, true);
    frame_pacing.note_predictive_unbound_ready();
    let mut frame_scheduler = NativeFrameScheduler::new_with_refresh_interval_ns(6_060_606, 0);
    frame_scheduler.note_ready_frame(None);
    let rendered_at = now(12_150_000);
    let result = AtomicEglGbmScanout::bind_ready_deferred_o1_on_swapchain(
        &mut swapchain,
        &mut output_transactions,
        &mut frame_pacing,
        &mut frame_scheduler,
        1,
        rendered_at,
        DeferredO1BindingOrigin::RenderCompletion,
        rendered_at,
    )
    .expect("render-completion bind uses existing predecessor authority");
    assert!(matches!(result, DeferredO1BindingResult::Bound { .. }));
    let FramePresentationReservation::Fixed(target) = swapchain
        .ready_identity()
        .expect("bound READY frame")
        .reservation
    else {
        panic!("successful render-completion binding fixes the target");
    };
    let timing = swapchain
        .ready
        .as_ref()
        .and_then(|frame| frame.deferred_o1_binding_timing)
        .expect("render-completion bind records frame timing evidence");
    assert_eq!(timing.origin, DeferredO1BindingOrigin::RenderCompletion);
    assert_eq!(timing.authority_observed_at, rendered_at);
    assert!(timing.bound_committed_at.is_some());
    assert_eq!(target.physical_claim().sequence, 3);
}

#[test]
fn unbound_o1_is_not_an_overtake_owner_or_submit_candidate() {
    let (mut swapchain, _predecessor_token) =
        swapchain_with_submitted_target(predictive_test_target(1, 6_060_606));
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("pending predecessor anchor");
    let slot = swapchain
        .acquire_render_slot()
        .expect("deferred render slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 12_121_212),
            predecessor,
        ))
        .expect("deferred frame becomes ready");
    let actual_claim = PrimaryRefreshClaim {
        sequence: 2,
        presentation_time: MonotonicTimestampNs::new(12_121_212),
        clock_generation: 1,
    };
    assert_eq!(
        swapchain.revalidate_physical_primary_presentation(actual_claim),
        PhysicalPrimaryClaimRevalidation::Valid
    );
    assert!(
        swapchain
            .take_ready_for_worker(PageFlipToken::new(99).expect("worker token"), now(1))
            .is_err()
    );
    assert!(swapchain.take_ready_for_submission().is_err());
    assert!(swapchain.ready_is_deferred_o1());
}

#[test]
fn deferred_o1_rejects_stale_predecessor_identity() {
    let (mut swapchain, predecessor_token) =
        swapchain_with_submitted_target(predictive_test_target(1, 6_060_606));
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("pending predecessor anchor");
    let slot = swapchain
        .acquire_render_slot()
        .expect("deferred render slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 12_121_212),
            predecessor,
        ))
        .expect("deferred frame becomes ready");
    let claim = PrimaryRefreshClaim {
        sequence: 2,
        presentation_time: MonotonicTimestampNs::new(12_121_212),
        clock_generation: 1,
    };
    complete_physical_predecessor(&mut swapchain, predecessor_token, claim);
    swapchain.last_presented_primary_anchor = Some((
        O1PredecessorAnchor {
            frame_id: predecessor.frame_id.saturating_add(1),
            ..predecessor
        },
        claim,
    ));
    assert_eq!(
        swapchain.deferred_o1_binding_readiness(1),
        DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::IdentityMismatch)
    );
    assert_eq!(
        swapchain.deferred_o1_binding_failure(1),
        Some(DeferredO1BindingFailure::IdentityMismatch)
    );
    assert!(swapchain.ready_is_deferred_o1());
    assert_eq!(
        swapchain
            .ready
            .as_ref()
            .and_then(|frame| frame.deferred_o1_binding_timing),
        None,
        "stale predecessor ownership does not attach binding evidence"
    );
}

#[test]
fn deferred_o1_rejects_stale_output_generation() {
    let (mut swapchain, predecessor_token) =
        swapchain_with_submitted_target(predictive_test_target(1, 6_060_606));
    let predecessor = swapchain
        .deferred_o1_predecessor()
        .expect("pending predecessor anchor");
    let slot = swapchain
        .acquire_render_slot()
        .expect("deferred render slot");
    swapchain
        .finish_render_owned(test_deferred_frame(
            &swapchain,
            slot,
            predictive_test_target(2, 12_121_212),
            predecessor,
        ))
        .expect("deferred frame becomes ready");
    complete_physical_predecessor(
        &mut swapchain,
        predecessor_token,
        PrimaryRefreshClaim {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(12_121_212),
            clock_generation: 1,
        },
    );
    assert_eq!(
        swapchain.deferred_o1_binding_failure(2),
        Some(DeferredO1BindingFailure::GenerationMismatch)
    );
    assert!(swapchain.ready_is_deferred_o1());
    assert_eq!(
        swapchain
            .ready
            .as_ref()
            .and_then(|frame| frame.deferred_o1_binding_timing),
        None,
        "stale generation ownership does not attach binding evidence"
    );
}
