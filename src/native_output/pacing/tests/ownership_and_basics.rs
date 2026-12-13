use super::*;

#[test]
fn physical_ready_owned_by_active_pacing_frame_terminalizes_after_overtake() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::ReactiveDouble, false);
    let physical_ready = predictive_physical_identity(9, 12);
    pacing
        .bind_physical_output_frame(physical_ready)
        .expect("rendered physical READY binds to the active logical owner");

    assert!(pacing.active.is_some());
    assert!(pacing.ready.is_none());
    assert!(pacing.active_physical_identity() == Some(physical_ready));
    assert!(
        !pacing.abandon_ready_frame(),
        "the live failure state has no separate pacing READY lane"
    );

    pacing
        .terminalize_unsubmitted_physical_frame(physical_ready)
        .expect("exact active physical owner is terminalized instead of reported missing");

    assert!(!pacing.has_unsettled_output_frame_ownership());
    assert_eq!(pacing.active_physical_identity(), None);
    assert_eq!(pacing.unsubmitted_physical_identity(), None);
}

#[test]
fn deferred_physical_ready_moves_to_ready_before_a_successor_binds() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing
        .note_render_started(NativeOutputPacingMode::ReactiveDouble, false)
        .unwrap();
    let first_ready = predictive_physical_identity(9, 12);
    pacing.bind_physical_output_frame(first_ready).unwrap();

    pacing.note_ready_frame(2, false);
    assert_eq!(pacing.active, None);
    assert_eq!(pacing.ready_physical_identity, Some(first_ready));

    pacing.queue_visual(3, 2);
    pacing
        .note_render_started(NativeOutputPacingMode::ReactiveDouble, false)
        .unwrap();
    let successor = predictive_physical_identity(10, 13);
    pacing
        .bind_physical_output_frame(successor)
        .expect("a deferred READY owner and its successor occupy separate lanes");

    assert_eq!(pacing.ready_physical_identity, Some(first_ready));
    assert_eq!(pacing.active_physical_identity(), Some(successor));
}

#[test]
fn frame_ids_are_nonzero_and_wrap_to_one() {
    let mut ids = NativeOutputFrameIdSequence::new(u64::MAX);
    assert_eq!(ids.next().get(), u64::MAX);
    assert_eq!(ids.next().get(), 1);
}

#[test]
fn worker_reservation_ids_are_nonzero_and_wrap_to_one() {
    let mut ids = WorkerPacingReservationIdSequence::new(u64::MAX);
    assert_eq!(ids.next().get(), u64::MAX);
    assert_eq!(ids.next().get(), 1);
}

#[test]
fn bounded_samples_report_nearest_rank_percentiles() {
    let mut samples = BoundedSamples::<4>::default();
    for sample in [40, 10, 30, 20, 50] {
        samples.record(sample);
    }
    assert_eq!(samples.len(), 4);
    assert_eq!(samples.percentiles(), (20, 50, 50));
}

#[test]
fn refresh_misses_use_documented_half_interval_tolerance() {
    let mut misses = RefreshMissBuckets::default();
    for interval in [9_000, 9_001, 15_000, 15_001, 21_000, 21_001] {
        misses.record(interval, 6_000);
    }
    assert_eq!(misses.on_time, 1);
    assert_eq!(misses.missed_1x, 2);
    assert_eq!(misses.missed_2x, 2);
    assert_eq!(misses.missed_3x_or_more, 1);
}

#[test]
fn long_idle_gap_is_not_classified_as_an_active_refresh_miss() {
    assert!(is_active_refresh_interval(18_181, 6_060));
    assert!(!is_active_refresh_interval(60_000, 6_060));
}

#[test]
fn pacing_line_is_compact_and_prefixed() {
    let line = pacing_line(
        "wait_for_buffer",
        &[PacingField::u64("frame_id", 7), PacingField::none("ready")],
    );
    assert_eq!(
        line,
        "typhon pacing: event=wait_for_buffer frame_id=7 ready=none"
    );
}

#[test]
fn snapshot_fields_use_stable_slot_values_only() {
    let fields = snapshot_fields(NativeScanoutBufferSnapshot {
        backend: crate::native_output::scanout::NativeScanoutKind::AtomicEglGbmExplicit,
        capacity: None,
        current: None,
        pending: None,
        ready: None,
        free_count: None,
        gbm_surface_has_free_buffers: Some(false),
    });
    assert_eq!(
        pacing_line("decision", &fields),
        "typhon pacing: event=decision backend=atomic-egl-gbm-explicit capacity=none current=none pending=none ready=none free_count=none gbm_surface_has_free_buffers=false"
    );
}

#[test]
fn verbose_trace_drops_when_full_without_blocking() {
    let (sender, _receiver) = sync_channel(1);
    let sink = NativeTraceSink {
        sender,
        dropped: Arc::new(AtomicU64::new(0)),
    };
    sink.send("queued".to_string());
    let started = Instant::now();
    sink.send("dropped".to_string());

    assert_eq!(sink.dropped_entries(), 1);
    assert!(started.elapsed().as_millis() < 50);
}

#[test]
fn reactive_double_metrics_never_report_predictive_or_ready_work() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::ReactiveDouble, false);
    pacing.note_submit(41, 2, false, NativeOutputPacingMode::ReactiveDouble);

    assert_eq!(pacing.reactive_double_frames, 1);
    assert_eq!(pacing.reactive_double_immediate_submits, 1);
    assert_eq!(pacing.predictive_render_ahead_attempts, 0);
    assert_eq!(pacing.predictive_render_ahead_ready, 0);
    assert_eq!(pacing.predictive_ready_submits, 0);
    assert_eq!(pacing.normal_ready_wait_count, 0);
}

#[test]
fn predictive_ready_count_cannot_exceed_attempt_count() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    pacing.note_submit(41, 3, true, NativeOutputPacingMode::PredictiveTriple);

    assert_eq!(pacing.predictive_render_ahead_attempts, 1);
    assert_eq!(pacing.predictive_render_ahead_ready, 1);
    assert_eq!(pacing.predictive_ready_submits, 1);
    assert_eq!(pacing.predictive_ready_created, 1);
    assert_eq!(pacing.predictive_ready_submitted, 1);
    assert_eq!(
        pacing.predictive_ready_created,
        pacing.predictive_ready_submitted
            + pacing.predictive_ready_overtaken_ready
            + pacing.predictive_ready_overtaken_worker_queued
            + pacing.predictive_ready_other_safe_abandonment
            + pacing.predictive_ready_failed
            + pacing.predictive_ready_current_at_shutdown
    );
    assert!(pacing.predictive_render_ahead_ready <= pacing.predictive_render_ahead_attempts);
}

#[test]
fn unbound_counters_only_track_predictive_unbound_lifecycle() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    pacing.note_ready_frame(2, true);
    assert_eq!(pacing.predictive_unbound_created, 0);
    assert_eq!(pacing.predictive_unbound_ready, 0);

    pacing.note_predictive_unbound_created();
    pacing.note_predictive_unbound_ready();
    assert_eq!(pacing.predictive_unbound_created, 1);
    assert_eq!(pacing.predictive_unbound_ready, 1);
}

#[test]
fn predictive_ready_lifecycle_reconciles_safe_overtake_failure_and_shutdown() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(2, true);
    assert!(pacing.abandon_ready_frame());

    pacing.queue_visual(3, 2);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(4, true);
    let worker_overtaken = pacing.ready.expect("worker-overtaken ready frame").get();
    pacing.note_predictive_ready_overtaken_worker_queued(Some(worker_overtaken));

    pacing.queue_visual(5, 3);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(6, true);
    let safely_abandoned = pacing.ready.expect("safely abandoned ready frame").get();
    pacing.note_predictive_ready_other_safe_abandonment(Some(safely_abandoned));

    pacing.queue_visual(7, 4);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(8, true);
    let reserved = pacing
        .reserve_worker_submission(true)
        .expect("reserve predictive ready worker submission")
        .expect("predictive ready frame identity");
    assert!(pacing.cancel_worker_submission(Some(reserved)));

    pacing.queue_visual(9, 5);
    pacing.note_render_started(NativeOutputPacingMode::PredictiveTriple, true);
    pacing.note_ready_frame(10, true);
    pacing.note_predictive_o1_current_at_shutdown();

    assert_eq!(pacing.predictive_ready_created, 5);
    assert_eq!(pacing.predictive_ready_submitted, 0);
    assert_eq!(pacing.predictive_ready_overtaken_ready, 1);
    assert_eq!(pacing.predictive_ready_overtaken_worker_queued, 1);
    assert_eq!(pacing.predictive_ready_other_safe_abandonment, 1);
    assert_eq!(pacing.predictive_ready_failed, 1);
    assert_eq!(pacing.predictive_ready_current_at_shutdown, 1);
    assert_eq!(
        pacing.predictive_ready_created,
        pacing.predictive_ready_submitted
            + pacing.predictive_ready_overtaken_ready
            + pacing.predictive_ready_overtaken_worker_queued
            + pacing.predictive_ready_other_safe_abandonment
            + pacing.predictive_ready_failed
            + pacing.predictive_ready_current_at_shutdown
    );
}

#[test]
fn session_recovery_retires_pending_ready_and_active_lanes() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    let mode = NativeOutputPacingMode::ReactiveDouble;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(mode, false).unwrap();
    pacing.bind_physical_output_frame(predictive_physical_identity(9, 12)).unwrap();
    pacing.note_submit(41, 2, false, mode);
    pacing.queue_visual(3, 2);
    pacing.note_render_started(mode, false).unwrap();
    pacing.bind_physical_output_frame(predictive_physical_identity(10, 13)).unwrap();
    pacing.note_ready_frame(4, false);
    pacing.queue_visual(5, 3);
    pacing.note_render_started(mode, false).unwrap();
    pacing.bind_physical_output_frame(predictive_physical_identity(11, 14)).unwrap();
    assert!(pacing.pending.is_some() && pacing.ready.is_some() && pacing.active.is_some());
    pacing.retire_after_session_recovery().unwrap();
    assert!(!pacing.has_unsettled_output_frame_ownership());
    assert!(pacing.pending_token.is_none());
    assert!(pacing.unsubmitted_physical_identity().is_none());
    pacing.rebase_after_output_epoch();
    pacing.queue_visual(6, 4);
    assert!(pacing.active.is_some());
}
#[test]
fn session_recovery_retires_unbound_ready_and_worker_ticket() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.note_render_started(NativeOutputPacingMode::ReactiveDouble, false).unwrap();
    pacing.note_ready_frame(2, false);
    let ticket = pacing.reserve_worker_submission(true).unwrap().unwrap();
    assert_eq!(pacing.worker_reservation, Some(ticket));
    pacing.retire_after_session_recovery().unwrap();
    assert!(!pacing.has_unsettled_output_frame_ownership());
    assert!(pacing.ready_worker_reservation_id.is_none());
}
#[test]
fn session_recovery_rejects_live_render_worker_owner() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.queue_visual(1, 1);
    pacing.render_worker_owner = pacing.active;
    assert!(pacing.retire_after_session_recovery().is_err());
    assert!(pacing.active.is_some());
    assert!(pacing.render_worker_owner.is_some());
}
