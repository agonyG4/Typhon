use super::*;

#[test]
fn presentation_miss_entry_has_a_dedicated_adaptive_metric() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;

    pacing.note_adaptive_transition(
        AdaptiveBufferingMode::Double,
        AdaptiveBufferingMode::Triple,
        Some(ProvenDeadlineMiss::KmsApplyGuard),
    );

    assert_eq!(pacing.adaptive_triple_entries_predicted, 0);
    assert_eq!(pacing.adaptive_triple_entries_proven_render_miss, 0);
    assert_eq!(pacing.adaptive_triple_entries_proven_submit_miss, 0);
    assert_eq!(pacing.adaptive_triple_entries_proven_presentation_miss, 1);
}

#[test]
fn deadline_state_stress_has_no_expired_wait_or_immediate_wake_loop() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    for frame in 0..1_000_u64 {
        let now = frame * 6_060_606;
        pacing.note_deadline_state(SchedulerDecision::Render, now, None, None, false, false);
    }

    assert_eq!(pacing.expired_deadline_wait_count, 0);
    assert_eq!(pacing.repeated_immediate_timer_wake_count, 0);
    assert_eq!(pacing.multiple_deadline_owner_violation_count, 0);
}

#[test]
fn deadline_diagnostics_count_each_forbidden_state() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.note_deadline_state(
        SchedulerDecision::WaitForRefresh,
        10,
        None,
        Some(9),
        true,
        true,
    );
    pacing.note_deadline_state(
        SchedulerDecision::WaitForRefresh,
        10,
        None,
        Some(9),
        true,
        true,
    );

    assert_eq!(pacing.expired_deadline_wait_count, 2);
    assert_eq!(pacing.repeated_immediate_timer_wake_count, 1);
    assert_eq!(pacing.multiple_deadline_owner_violation_count, 2);
}

#[test]
fn active_pageflip_percentiles_exclude_idle_gaps() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    for now_ns in [6_060_000, 12_121_000, 24_241_000, 84_241_000, 90_301_000] {
        pacing.note_pageflip(now_ns, now_ns, 1, 6_060);
    }

    let timing = pacing.timing_metrics();
    assert_eq!(timing.active_pageflip_interval, (6_061, 12_120, 12_120));
    assert_eq!(pacing.idle_intervals_excluded, 1);
    assert_eq!(timing.pageflip_interval, (6_061, 60_000, 60_000));
}

#[test]
fn adaptive_direct_pageflip_does_not_train_fixed_target_metrics() {
    use oblivion_one::compositor::OutputPresentationMode;
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    let observation = ExplicitPresentationObservation {
        planned_sequence: 2,
        actual_sequence: 4,
        target_ns: 10_000_000,
        presented_ns: 22_000_000,
        composite_started_ns: 17_000_000,
        rendered_ns: 17_100_000,
        submit_started_ns: 17_000_000,
        submit_returned_ns: 17_100_000,
        reactive_double: true,
        target_reason: PresentationTargetReason::ReactiveDouble,
        target_selection: Default::default(),
        previous_primary_sequence: None,
        client_commit_ns: None,
        callback_reaction_ns: None,
        callback_admission_ns: None,
        callback_surface_id: None,
        callback_surface_is_exclusive: false,
        refresh_interval_ns: 6_060_637,
        render_missed: false,
        submit_missed: false,
        kms_slipped: false,
    };
    pacing.last_primary_sequence = Some(1);
    pacing.last_fast_client_surface_id = Some(7);
    for mode in [
        OutputPresentationMode::AdaptiveSync,
        OutputPresentationMode::AdaptiveAsync,
        OutputPresentationMode::Async,
    ] {
        pacing.note_direct_present(mode, observation);
    }
    assert_eq!(pacing.timing_metrics().target_error, (0, 0, 0));
    assert_eq!(pacing.reactive_double_actual_misses, 0);
    assert_eq!(pacing.last_primary_sequence, None);
    assert_eq!(pacing.last_fast_client_surface_id, None);
    assert_eq!(pacing.render_start_to_ready.percentiles(), (0, 0, 0));
    assert_eq!(pacing.submit_to_pageflip.percentiles(), (4900, 4900, 4900));
    assert_eq!(pacing.atomic_submit.percentiles(), (100, 100, 100));
    pacing.note_direct_present(OutputPresentationMode::Vsync, observation);
    assert_eq!(pacing.timing_metrics().target_error, (12000, 12000, 12000));
    assert_eq!(pacing.reactive_double_actual_misses, 2);
}

#[test]
fn content_clock_summary_exposes_bounded_stage_and_attribution_metrics() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.note_explicit_present(ExplicitPresentationObservation {
        planned_sequence: 4,
        actual_sequence: 2,
        target_ns: 1_018_181_818,
        presented_ns: 1_012_121_212,
        composite_started_ns: 1_010_000_000,
        rendered_ns: 1_011_000_000,
        submit_started_ns: 1_011_100_000,
        submit_returned_ns: 1_011_300_000,
        reactive_double: true,
        target_reason:
            oblivion_one::native::presentation_deadline::PresentationTargetReason::ReactiveDouble,
        target_selection: TargetSelectionEvidence {
            earliest_feasible_sequence: 2,
            binding: false,
        },
        previous_primary_sequence: Some(1),
        client_commit_ns: Some(1_009_500_000),
        callback_reaction_ns: Some(500_000),
        callback_admission_ns: None,
        callback_surface_id: Some(7),
        callback_surface_is_exclusive: true,
        refresh_interval_ns: 6_060_606,
        render_missed: false,
        submit_missed: false,
        kms_slipped: false,
    });

    let summary = pacing.content_summary_line();
    for field in [
        "event=native_content_frame_clock_summary",
        "primary_present_interval_p50_us=0",
        "callback_admission_to_next_commit_p50_us=500",
        "client_commit_to_render_start_p50_us=500",
        "render_start_to_ready_p50_us=1000",
        "ready_to_submit_p50_us=100",
        "submit_to_pageflip_p50_us=821",
        "selected_target_distance_intervals_p50=3",
        "actual_primary_distance_intervals_p50=1",
        "reactive_target_late_by_intervals=1",
        "fast_client_samples=1",
        "fast_candidate_seen=1",
        "fast_candidate_qualified=0",
        "fast_candidate_rejected_missing_admission=1",
        "content_attribution_target_hit=1",
        "prediction_total_cost_ns=0",
    ] {
        assert!(summary.contains(field), "missing content field {field}");
    }
}

#[test]
fn prediction_summary_exposes_selected_estimator_arithmetic() {
    let journal = oblivion_one::native::adaptive_buffering::AdaptiveRenderJournal::default();
    let prediction =
        journal.prediction_with_kms_guard(std::time::Duration::from_millis(10), 100_000);
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    pacing.note_prediction(prediction);

    let summary = pacing.content_summary_line();
    for field in [
        "prediction_independent_total_cost_ns=5350000",
        "prediction_warm_parallel_total_cost_ns=1350000",
        "prediction_independent_p90_floor_ns=1350000",
        "prediction_worker_non_ioctl_lead_ns=250000",
        "prediction_exact_render_ready_risk_ns=0",
        "prediction_exact_queue_ready_risk_ns=0",
        "prediction_parallel_service_ns=250000",
        "prediction_parallel_samples=0",
        "prediction_cold_wake_guard=false",
        "prediction_miss_recovery_remaining=0",
        "prediction_estimator_mode=cold_start",
        "prediction_total_cost_ns=5350000",
    ] {
        assert!(summary.contains(field), "missing estimator field {field}");
    }
}

#[test]
fn fast_client_population_requires_continuous_exact_surface_content() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    let refresh_ns = 6_060_606_u64;
    let base_ns = 1_000_000_000_u64;

    for frame in 0..128_u64 {
        let presented_ns = base_ns + frame * refresh_ns;
        pacing.note_explicit_present(ExplicitPresentationObservation {
            planned_sequence: frame + 1,
            actual_sequence: frame + 1,
            target_ns: presented_ns,
            presented_ns,
            composite_started_ns: presented_ns.saturating_sub(2_000_000),
            rendered_ns: presented_ns.saturating_sub(1_000_000),
            submit_started_ns: presented_ns.saturating_sub(900_000),
            submit_returned_ns: presented_ns.saturating_sub(700_000),
            reactive_double: false,
            target_reason:
                oblivion_one::native::presentation_deadline::PresentationTargetReason::Normal,
            target_selection: TargetSelectionEvidence {
                earliest_feasible_sequence: frame + 1,
                binding: false,
            },
            previous_primary_sequence: (frame > 0).then_some(frame),
            client_commit_ns: Some(presented_ns.saturating_sub(2_500_000)),
            callback_reaction_ns: Some(500_000),
            callback_admission_ns: Some(presented_ns.saturating_sub(3_000_000)),
            callback_surface_id: Some(7),
            callback_surface_is_exclusive: true,
            refresh_interval_ns: refresh_ns,
            render_missed: false,
            submit_missed: false,
            kms_slipped: false,
        });
    }

    let continuous_before_exclusions = pacing.fast_client_continuous_samples;
    assert_eq!(continuous_before_exclusions, 127);
    assert_eq!(
        pacing.fast_client_primary_present_intervals.percentiles(),
        (6_060, 6_060, 6_060)
    );
    assert_eq!(
        pacing
            .fast_client_actual_primary_distance_intervals
            .percentiles(),
        (1, 1, 1)
    );
    assert_eq!(pacing.fast_client_target_hit, 127);

    let summary = pacing.content_summary_line();
    for field in [
        "fast_client_continuous_samples=127",
        "fast_candidate_seen=128",
        "fast_candidate_qualified=128",
        "fast_continuity_seeded=1",
        "fast_continuity_sampled=127",
        "fast_client_primary_present_interval_p50_us=6060",
        "fast_client_actual_primary_distance_p50=1",
        "fast_client_missed_refresh_1x=0",
        "fast_client_target_hit=127",
    ] {
        assert!(summary.contains(field), "missing fast-client field {field}");
    }

    let idle_presented_ns = base_ns + 128 * refresh_ns + 100 * refresh_ns;
    pacing.note_explicit_present(ExplicitPresentationObservation {
        planned_sequence: 129,
        actual_sequence: 129,
        target_ns: idle_presented_ns,
        presented_ns: idle_presented_ns,
        composite_started_ns: idle_presented_ns.saturating_sub(2_000_000),
        rendered_ns: idle_presented_ns.saturating_sub(1_000_000),
        submit_started_ns: idle_presented_ns.saturating_sub(900_000),
        submit_returned_ns: idle_presented_ns.saturating_sub(700_000),
        reactive_double: false,
        target_reason:
            oblivion_one::native::presentation_deadline::PresentationTargetReason::Normal,
        target_selection: TargetSelectionEvidence {
            earliest_feasible_sequence: 129,
            binding: false,
        },
        previous_primary_sequence: Some(128),
        client_commit_ns: Some(idle_presented_ns.saturating_sub(2_500_000)),
        callback_reaction_ns: Some(idle_presented_ns.saturating_sub(base_ns + 127 * refresh_ns)),
        callback_admission_ns: Some(base_ns + 127 * refresh_ns),
        callback_surface_id: Some(7),
        callback_surface_is_exclusive: true,
        refresh_interval_ns: refresh_ns,
        render_missed: false,
        submit_missed: false,
        kms_slipped: false,
    });
    assert_eq!(
        pacing.fast_client_continuous_samples,
        continuous_before_exclusions
    );

    let next_presented_ns = idle_presented_ns + refresh_ns;
    pacing.note_explicit_present(ExplicitPresentationObservation {
        planned_sequence: 130,
        actual_sequence: 130,
        target_ns: next_presented_ns,
        presented_ns: next_presented_ns,
        composite_started_ns: next_presented_ns.saturating_sub(2_000_000),
        rendered_ns: next_presented_ns.saturating_sub(1_000_000),
        submit_started_ns: next_presented_ns.saturating_sub(900_000),
        submit_returned_ns: next_presented_ns.saturating_sub(700_000),
        reactive_double: false,
        target_reason:
            oblivion_one::native::presentation_deadline::PresentationTargetReason::Normal,
        target_selection: TargetSelectionEvidence {
            earliest_feasible_sequence: 130,
            binding: false,
        },
        previous_primary_sequence: Some(129),
        client_commit_ns: Some(next_presented_ns.saturating_sub(2_500_000)),
        callback_reaction_ns: Some(3_000_000),
        callback_admission_ns: Some(next_presented_ns.saturating_sub(3_500_000)),
        callback_surface_id: Some(7),
        callback_surface_is_exclusive: true,
        refresh_interval_ns: refresh_ns,
        render_missed: false,
        submit_missed: false,
        kms_slipped: false,
    });
    assert_eq!(
        pacing.fast_client_continuous_samples,
        continuous_before_exclusions
    );

    let ambiguous_presented_ns = next_presented_ns + refresh_ns;
    pacing.note_explicit_present(ExplicitPresentationObservation {
        planned_sequence: 131,
        actual_sequence: 131,
        target_ns: ambiguous_presented_ns,
        presented_ns: ambiguous_presented_ns,
        composite_started_ns: ambiguous_presented_ns.saturating_sub(2_000_000),
        rendered_ns: ambiguous_presented_ns.saturating_sub(1_000_000),
        submit_started_ns: ambiguous_presented_ns.saturating_sub(900_000),
        submit_returned_ns: ambiguous_presented_ns.saturating_sub(700_000),
        reactive_double: false,
        target_reason:
            oblivion_one::native::presentation_deadline::PresentationTargetReason::Normal,
        target_selection: TargetSelectionEvidence {
            earliest_feasible_sequence: 131,
            binding: false,
        },
        previous_primary_sequence: Some(130),
        client_commit_ns: Some(ambiguous_presented_ns.saturating_sub(2_500_000)),
        callback_reaction_ns: Some(500_000),
        callback_admission_ns: Some(ambiguous_presented_ns.saturating_sub(3_000_000)),
        callback_surface_id: Some(7),
        callback_surface_is_exclusive: false,
        refresh_interval_ns: refresh_ns,
        render_missed: false,
        submit_missed: false,
        kms_slipped: false,
    });
    assert_eq!(
        pacing.fast_client_continuous_samples,
        continuous_before_exclusions
    );
}

#[test]
fn fast_candidate_diagnostics_account_for_qualification_and_continuity_outcomes() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    let refresh_ns = 6_060_606_u64;
    let mut observation = ExplicitPresentationObservation {
        planned_sequence: 1,
        actual_sequence: 1,
        target_ns: 10_000_000,
        presented_ns: 10_000_000,
        composite_started_ns: 8_000_000,
        rendered_ns: 9_000_000,
        submit_started_ns: 9_100_000,
        submit_returned_ns: 9_300_000,
        reactive_double: false,
        target_reason:
            oblivion_one::native::presentation_deadline::PresentationTargetReason::Normal,
        target_selection: TargetSelectionEvidence {
            earliest_feasible_sequence: 1,
            binding: false,
        },
        previous_primary_sequence: None,
        client_commit_ns: Some(7_500_000),
        callback_reaction_ns: Some(500_000),
        callback_admission_ns: Some(7_000_000),
        callback_surface_id: Some(7),
        callback_surface_is_exclusive: true,
        refresh_interval_ns: refresh_ns,
        render_missed: false,
        submit_missed: false,
        kms_slipped: false,
    };

    observation.callback_surface_id = None;
    pacing.note_explicit_present(observation);
    observation.callback_surface_id = Some(7);
    observation.callback_surface_is_exclusive = false;
    pacing.note_explicit_present(observation);
    observation.callback_surface_is_exclusive = true;
    observation.client_commit_ns = None;
    pacing.note_explicit_present(observation);
    observation.client_commit_ns = Some(7_500_000);
    observation.callback_admission_ns = None;
    pacing.note_explicit_present(observation);

    pacing.note_pageflip(1_000_000, 1_000_000, 1, refresh_ns / 1_000);
    observation.callback_admission_ns = Some(8_000_000);
    observation.client_commit_ns = Some(8_500_000);
    pacing.note_explicit_present(observation);

    pacing.last_pageflip_ns = None;
    observation.presented_ns = 20_000_000;
    observation.target_ns = observation.presented_ns;
    observation.callback_admission_ns = Some(17_000_000);
    observation.client_commit_ns = Some(16_500_000);
    pacing.note_explicit_present(observation);
    observation.callback_surface_id = Some(8);
    observation.presented_ns = 30_000_000;
    observation.target_ns = observation.presented_ns;
    observation.callback_admission_ns = Some(27_000_000);
    observation.client_commit_ns = Some(26_500_000);
    pacing.note_explicit_present(observation);
    observation.presented_ns = 35_000_000;
    observation.target_ns = observation.presented_ns;
    observation.callback_admission_ns = Some(32_000_000);
    observation.client_commit_ns = Some(31_500_000);
    pacing.note_explicit_present(observation);
    observation.presented_ns = 40_000_000;
    observation.target_ns = observation.presented_ns;
    observation.client_commit_ns = Some(31_500_000);
    observation.callback_admission_ns = Some(37_000_000);
    pacing.note_explicit_present(observation);

    pacing.last_fast_client_surface_id = Some(8);
    pacing.last_fast_client_commit_ns = Some(26_500_000);
    pacing.last_fast_client_presented_ns = None;
    observation.presented_ns = 50_000_000;
    observation.target_ns = observation.presented_ns;
    observation.client_commit_ns = Some(46_500_000);
    observation.callback_admission_ns = Some(47_000_000);
    pacing.note_explicit_present(observation);

    assert_eq!(pacing.fast_candidate_seen, 10);
    assert_eq!(pacing.fast_candidate_qualified, 5);
    assert_eq!(pacing.fast_candidate_rejected_missing_surface, 1);
    assert_eq!(pacing.fast_candidate_rejected_nonexclusive_surface, 1);
    assert_eq!(pacing.fast_candidate_rejected_missing_commit, 1);
    assert_eq!(pacing.fast_candidate_rejected_missing_admission, 1);
    assert_eq!(pacing.fast_candidate_rejected_callback_handoff, 1);
    assert_eq!(pacing.fast_continuity_seeded, 1);
    assert_eq!(pacing.fast_continuity_sampled, 1);
    assert_eq!(pacing.fast_continuity_broken_surface_change, 1);
    assert_eq!(pacing.fast_continuity_broken_nonmonotonic_commit, 1);
    assert_eq!(pacing.fast_continuity_broken_missing_previous_present, 1);
    assert_eq!(
        pacing.fast_candidate_seen,
        pacing.fast_candidate_qualified
            + pacing.fast_candidate_rejected_missing_surface
            + pacing.fast_candidate_rejected_nonexclusive_surface
            + pacing.fast_candidate_rejected_missing_commit
            + pacing.fast_candidate_rejected_missing_admission
            + pacing.fast_candidate_rejected_callback_handoff
    );
}

#[test]
fn fast_client_population_keeps_outstanding_five_refresh_compositor_tail() {
    let mut pacing = NativeFramePacing::from_env();
    pacing.enabled = true;
    let refresh_ns = 6_060_606_u64;
    let first_presented_ns = 1_000_000_000_u64;

    let observation =
        |presented_ns: u64, commit_ns: u64, admission_ns: u64| ExplicitPresentationObservation {
            planned_sequence: 1,
            actual_sequence: 1,
            target_ns: presented_ns,
            presented_ns,
            composite_started_ns: presented_ns.saturating_sub(2_000_000),
            rendered_ns: presented_ns.saturating_sub(1_000_000),
            submit_started_ns: presented_ns.saturating_sub(900_000),
            submit_returned_ns: presented_ns.saturating_sub(700_000),
            reactive_double: false,
            target_reason:
                oblivion_one::native::presentation_deadline::PresentationTargetReason::Normal,
            target_selection: TargetSelectionEvidence {
                earliest_feasible_sequence: 1,
                binding: false,
            },
            previous_primary_sequence: None,
            client_commit_ns: Some(commit_ns),
            callback_reaction_ns: Some(500_000),
            callback_admission_ns: Some(admission_ns),
            callback_surface_id: Some(7),
            callback_surface_is_exclusive: true,
            refresh_interval_ns: refresh_ns,
            render_missed: false,
            submit_missed: false,
            kms_slipped: false,
        };

    pacing.note_explicit_present(observation(
        first_presented_ns,
        first_presented_ns.saturating_sub(2_500_000),
        first_presented_ns.saturating_sub(3_000_000),
    ));
    pacing.note_explicit_present(observation(
        first_presented_ns + 5 * refresh_ns,
        first_presented_ns + 1_000_000,
        first_presented_ns + 500_000,
    ));

    assert_eq!(pacing.fast_client_continuous_samples, 1);
    assert_eq!(
        pacing.fast_client_primary_present_intervals.percentiles(),
        (30_303, 30_303, 30_303)
    );
    assert_eq!(pacing.fast_client_misses.missed_3x_or_more, 1);
    assert_eq!(pacing.fast_client_samples, 2);
}

#[test]
fn content_cadence_attribution_distinguishes_client_target_and_stage_limits() {
    let classify = |reaction_ns,
                    selected_distance,
                    target_feasible,
                    render_missed,
                    submit_missed,
                    kms_slipped| {
        classify_content_frame(
            false,
            reaction_ns,
            2_000_000,
            selected_distance,
            1,
            TargetSelectionEvidence {
                earliest_feasible_sequence: if target_feasible {
                    selected_distance.saturating_sub(2)
                } else {
                    selected_distance
                },
                binding: target_feasible,
            },
            1,
            render_missed,
            submit_missed,
            kms_slipped,
        )
    };

    assert_eq!(
        classify(Some(3_000_000), 1, false, false, false, false),
        ContentCadenceAttribution::ClientLimited
    );
    assert_eq!(
        classify(Some(500_000), 3, true, false, false, false),
        ContentCadenceAttribution::TargetHit
    );
    assert_eq!(
        classify_content_frame(
            false,
            Some(500_000),
            2_000_000,
            3,
            3,
            TargetSelectionEvidence {
                earliest_feasible_sequence: 1,
                binding: true,
            },
            1,
            false,
            false,
            false,
        ),
        ContentCadenceAttribution::TargetLimited
    );
    assert_eq!(
        classify(Some(500_000), 1, false, true, false, false),
        ContentCadenceAttribution::RenderLimited
    );
    assert_eq!(
        classify(Some(500_000), 1, false, false, true, false),
        ContentCadenceAttribution::SubmitLimited
    );
    assert_eq!(
        classify(Some(500_000), 1, false, false, false, true),
        ContentCadenceAttribution::KmsLimited
    );
    assert_eq!(
        classify(Some(500_000), 1, false, false, false, false),
        ContentCadenceAttribution::TargetHit
    );
}
