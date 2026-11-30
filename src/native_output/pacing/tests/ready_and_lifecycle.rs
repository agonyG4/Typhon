use super::*;

#[test]
fn pacing_summary_exports_reactive_and_deadline_owner_counters() {
    let summary = NativeFramePacing::from_env().summary_line(0, 0);
    for field in [
        "reactive_double_frames=0",
        "reactive_double_immediate_submits=0",
        "reactive_double_actual_misses=0",
        "advisory_dispatch_slips=0",
        "predictive_render_ahead_attempts=0",
        "predictive_render_ahead_ready=0",
        "predictive_ready_submits=0",
        "predictive_ready_created=0",
        "predictive_unbound_created=0",
        "predictive_unbound_ready=0",
        "predictive_bound_after_predecessor_pageflip=0",
        "predictive_bound_after_render_completion=0",
        "predictive_binding_advanced_intervals=0",
        "predictive_unbound_abandoned_identity=0",
        "predictive_unbound_abandoned_generation=0",
        "predictive_ready_submitted=0",
        "predictive_ready_overtaken_ready=0",
        "predictive_ready_overtaken_worker_queued=0",
        "predictive_ready_other_safe_abandonment=0",
        "predictive_ready_failed=0",
        "predictive_ready_current_at_shutdown=0",
        "normal_ready_wait_count=0",
        "scheduled_normal_target_count=0",
        "expired_deadline_wait_count=0",
        "repeated_immediate_timer_wake_count=0",
        "multiple_deadline_owner_violation_count=0",
        "target_identity_reuse_after_abandonment=0",
        "physical_claim_overtake_ready=0",
        "physical_claim_overtake_worker_queued=0",
        "physical_claim_overtake_recoveries=0",
        "physical_claim_overtake_recovery_failures=0",
        "physical_claim_fatal_violations=0",
        "physical_claim_floor_corrections=0",
        "active_pageflip_interval_p50_us=0",
        "active_pageflip_interval_p95_us=0",
        "active_pageflip_interval_p99_us=0",
        "adaptive_triple_entries_proven_presentation_miss=0",
    ] {
        assert!(summary.contains(field), "missing summary field {field}");
    }
}

#[test]
fn advisory_dispatch_slips_are_bounded_in_the_pacing_summary() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.note_advisory_dispatch_slip();
    pacing.note_advisory_dispatch_slip();

    assert_eq!(pacing.advisory_dispatch_slips, 2);
    assert!(
        pacing
            .summary_line(0, 0)
            .contains("advisory_dispatch_slips=2")
    );
}

#[test]
fn pacing_summary_exports_exact_pipeline_wait_reasons() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.note_pipeline_wait(PipelineWaitReason::FuturePrimaryDepthFull);
    pacing.note_pipeline_wait(PipelineWaitReason::KernelCommitPending);

    let summary = pacing.summary_line(0, 0);
    assert!(summary.contains("pipeline_wait_future_primary_depth_full=1"));
    assert!(summary.contains("pipeline_wait_kernel_commit_pending=1"));
    assert!(summary.contains("pipeline_wait_direct_steady_state=0"));
}

#[test]
fn normal_ready_wait_does_not_count_as_predictive_o1() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, false);
    pacing.note_ready_frame(2, true);

    assert_eq!(pacing.normal_ready_wait_count, 1);
    assert_eq!(pacing.predictive_render_ahead_ready, 0);
    assert_eq!(pacing.predictive_ready_created, 0);
    assert!(
        pacing
            .summary_line(0, 0)
            .contains("predictive_o1_created=0")
    );
}

#[test]
fn reactive_ready_wait_then_submit_counts_one_wait() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::ReactiveDouble, false);
    pacing.note_ready_frame(2, true);
    pacing.note_submit(41, 3, true, NativeOutputPacingMode::ReactiveDouble);

    assert_eq!(pacing.normal_ready_wait_count, 1);
}

#[test]
fn repeated_submit_observation_does_not_recount_ready_wait() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::ReactiveDouble, false);
    pacing.note_ready_frame(2, true);
    pacing.note_submit(41, 3, true, NativeOutputPacingMode::ReactiveDouble);
    pacing.note_submit(42, 4, true, NativeOutputPacingMode::ReactiveDouble);

    assert_eq!(pacing.normal_ready_wait_count, 1);
}

#[test]
fn multiple_normal_ready_waits_count_each_frame_once() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    for sequence in 1..=3 {
        pacing.queue_visual(sequence * 10, sequence);
        pacing.note_render_started(NativeOutputPacingMode::ReactiveDouble, false);
        pacing.note_ready_frame(sequence * 10 + 1, true);
        pacing.note_submit(
            sequence * 10 + 2,
            sequence * 10 + 2,
            true,
            NativeOutputPacingMode::ReactiveDouble,
        );
    }

    assert_eq!(pacing.normal_ready_wait_count, 3);
}

#[test]
fn predictive_and_normal_ready_waits_reconcile_independently() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    for sequence in 1..=2 {
        pacing.queue_visual(sequence * 10, sequence);
        pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
        pacing.note_ready_frame(sequence * 10 + 1, true);
        pacing.note_submit(
            sequence * 10 + 2,
            sequence * 10 + 2,
            true,
            NativeOutputPacingMode::PredictiveTriple,
        );
        pacing.note_pageflip(
            sequence * 10 + 3,
            sequence * 10 + 2,
            sequence * 10 + 2,
            6_060,
        );
    }
    for sequence in 1..=3 {
        pacing.queue_visual(sequence * 20, sequence + 2);
        pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, false);
        pacing.note_ready_frame(sequence * 20 + 1, true);
        pacing.note_submit(
            sequence * 20 + 2,
            sequence * 20 + 2,
            true,
            NativeOutputPacingMode::PredictiveTriple,
        );
        pacing.note_pageflip(
            sequence * 20 + 3,
            sequence * 20 + 2,
            sequence * 20 + 2,
            6_060,
        );
    }

    assert_eq!(pacing.predictive_render_ahead_attempts, 2);
    assert_eq!(pacing.predictive_render_ahead_ready, 2);
    assert_eq!(pacing.predictive_ready_created, 2);
    assert_eq!(pacing.normal_ready_wait_count, 3);
    assert!(
        pacing
            .summary_line(0, 0)
            .contains("predictive_o1_render_ready=2")
    );
}

#[test]
fn overlapping_predictive_ready_frames_reconcile_by_exact_worker_identity() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    let p1 = pacing
        .reserve_worker_submission(true)
        .unwrap()
        .expect("P1 worker reservation");

    pacing.queue_visual(3, 2);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(4, true);
    pacing
        .note_worker_submit_exact(Some(p1), 41, 5, NativeOutputPacingMode::PredictiveTriple)
        .unwrap();

    let p2 = pacing
        .reserve_worker_submission(true)
        .unwrap()
        .expect("P2 worker reservation");
    pacing
        .note_worker_submit_exact(Some(p2), 42, 6, NativeOutputPacingMode::PredictiveTriple)
        .unwrap();

    assert_eq!(pacing.predictive_ready_created, 2);
    assert_eq!(pacing.predictive_ready_submitted, 2);
    assert!(
        pacing
            .summary_line(0, 0)
            .contains("predictive_o1_submitted=2")
    );
}

#[test]
fn ready_terminal_does_not_choose_older_worker_entry() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    let older_worker = pacing
        .reserve_worker_submission(true)
        .unwrap()
        .expect("older worker reservation");
    let older_attempt = older_worker
        .predictive_attempt_id()
        .expect("older worker predictive attempt");

    pacing.queue_visual(3, 2);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(4, true);
    let newer_ready = pacing
        .ready_predictive_attempt
        .expect("newer ready predictive attempt");

    pacing.note_predictive_ready_other_safe_abandonment(Some(newer_ready.get()));

    assert_eq!(pacing.predictive_o1_other_safe_abandonment, 1);
    assert!(
        pacing
            .predictive_o1_lifecycle
            .contains_attempt(older_attempt)
    );
    assert!(!pacing.predictive_o1_lifecycle.contains_attempt(newer_ready));
}

#[test]
fn worker_terminal_does_not_choose_newer_ready_entry() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    let older_worker = pacing
        .reserve_worker_submission(true)
        .unwrap()
        .expect("older worker reservation");
    let older_attempt = older_worker
        .predictive_attempt_id()
        .expect("older worker predictive attempt");

    pacing.queue_visual(3, 2);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(4, true);
    let newer_ready = pacing
        .ready_predictive_attempt
        .expect("newer ready predictive attempt");

    pacing.note_predictive_ready_overtaken_worker_queued(Some(older_attempt.get()));

    assert_eq!(pacing.predictive_o1_other_safe_abandonment, 1);
    assert!(
        !pacing
            .predictive_o1_lifecycle
            .contains_attempt(older_attempt)
    );
    assert!(pacing.predictive_o1_lifecycle.contains_attempt(newer_ready));
}

#[test]
fn unknown_predictive_terminal_id_does_not_mutate_live_entry() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    let live = pacing.ready.expect("live ready frame").get();

    pacing.note_predictive_ready_other_safe_abandonment(Some(live.saturating_add(999)));

    assert_eq!(pacing.predictive_o1_other_safe_abandonment, 0);
    assert!(
        pacing
            .predictive_o1_lifecycle
            .contains_attempt(PredictiveO1AttemptId::new(live))
    );

    pacing.note_predictive_ready_other_safe_abandonment(Some(live));

    assert_eq!(pacing.predictive_o1_other_safe_abandonment, 1);
    assert!(
        !pacing
            .predictive_o1_lifecycle
            .contains_attempt(PredictiveO1AttemptId::new(live))
    );
}

#[test]
fn newer_predictive_ready_can_terminalize_before_older_pageflip() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    pacing.note_submit(41, 3, true, NativeOutputPacingMode::PredictiveTriple);

    pacing.queue_visual(4, 2);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(5, true);
    assert!(pacing.abandon_ready_frame());
    pacing.note_pageflip(6, 3, 41, 6_060);

    assert_eq!(pacing.predictive_ready_submitted, 1);
    assert_eq!(pacing.predictive_ready_overtaken_ready, 1);
    assert!(
        pacing
            .summary_line(0, 0)
            .contains("predictive_o1_terminal_reconciled=true")
    );
}

#[test]
fn duplicate_predictive_submit_terminal_is_counted_once() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    let id = pacing.reserve_worker_submission(true).unwrap();

    pacing
        .note_worker_submit_exact(id, 41, 3, NativeOutputPacingMode::PredictiveTriple)
        .unwrap();
    assert!(
        pacing
            .note_worker_submit_exact(id, 42, 4, NativeOutputPacingMode::PredictiveTriple,)
            .is_err()
    );

    assert_eq!(pacing.predictive_ready_submitted, 1);
    assert!(
        pacing
            .summary_line(0, 0)
            .contains("predictive_o1_submitted=1")
    );
}

#[test]
fn generation_abandonment_closes_exact_predictive_lifecycle() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    let frame_id = pacing.ready.map(NativeOutputFrameId::get);
    pacing.note_predictive_unbound_abandoned_generation(frame_id);

    assert_eq!(pacing.predictive_unbound_abandoned_generation, 1);
    assert!(
        pacing
            .summary_line(0, 0)
            .contains("predictive_o1_abandoned_generation=1")
    );
}

#[test]
fn identity_abandonment_closes_exact_predictive_lifecycle() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    let frame_id = pacing.ready.map(NativeOutputFrameId::get);
    pacing.note_predictive_unbound_abandoned_identity(frame_id);

    assert_eq!(pacing.predictive_unbound_abandoned_identity, 1);
    assert!(
        pacing
            .summary_line(0, 0)
            .contains("predictive_o1_abandoned_identity=1")
    );
}

#[test]
fn shutdown_reconciles_every_current_predictive_identity() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    pacing.queue_visual(3, 2);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);

    pacing.note_predictive_o1_current_at_shutdown();

    assert!(
        pacing
            .summary_line(0, 0)
            .contains("predictive_ready_current_at_shutdown=2")
    );
    assert!(
        pacing
            .summary_line(0, 0)
            .contains("predictive_o1_current_at_shutdown=2")
    );
}

#[test]
fn successful_predictive_lifecycle_reports_each_applicable_stage() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    pacing.note_predictive_unbound_ready();
    pacing.note_predictive_binding_after_render_completion(0);
    let id = pacing.reserve_worker_submission(true).unwrap();
    pacing
        .note_worker_submit_exact(id, 41, 3, NativeOutputPacingMode::PredictiveTriple)
        .unwrap();
    pacing.note_pageflip(4, 3, 41, 6_060);

    let summary = pacing.summary_line(0, 0);
    for field in [
        "predictive_o1_created=1",
        "predictive_o1_render_ready=1",
        "predictive_o1_ready_unbound=1",
        "predictive_o1_bound=1",
        "predictive_o1_worker_queued=1",
        "predictive_o1_submitted=1",
        "predictive_o1_presented=1",
        "predictive_o1_terminal_reconciled=true",
    ] {
        assert!(summary.contains(field), "missing summary field {field}");
    }
}

#[test]
fn normal_reactive_and_direct_paths_leave_predictive_o1_lifecycle_empty() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::ReactiveDouble, false);
    pacing.note_submit(41, 2, false, NativeOutputPacingMode::ReactiveDouble);
    pacing.note_pageflip(3, 2, 41, 6_060);

    pacing.queue_visual(4, 2);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, false);
    pacing.note_submit(42, 5, false, NativeOutputPacingMode::PredictiveTriple);
    pacing.note_pageflip(6, 5, 42, 6_060);

    pacing.queue_visual(7, 3);

    let summary = pacing.summary_line(0, 0);
    for field in [
        "predictive_o1_created=0",
        "predictive_o1_render_ready=0",
        "predictive_o1_submitted=0",
        "predictive_o1_presented=0",
    ] {
        assert!(summary.contains(field), "missing summary field {field}");
    }
}
