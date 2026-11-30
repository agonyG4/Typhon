use super::*;

#[test]
fn graph_gap_inter_wins_equal_post_gap_and_accounts_for_remainder() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(7, RenderPassKind::Composite, 64, None),
        200,
        300,
    );
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(8, RenderPassKind::Fragment, 64, None),
        600,
        700,
    );

    let record = resolve_test_total(&mut state, scope, 100, 1_000);
    let expected_gap_sum = (200 - 100) + (600 - 300) + (1_000 - 700);
    assert_eq!(record.pass_timed_ns(), 200);
    assert_eq!(record.graph_unattributed_ns(), 700);
    assert_eq!(expected_gap_sum, record.graph_unattributed_ns());

    let line = format_gpu_timing_line(&record);
    assert!(line.contains("graph_gap_attribution_available=1"));
    assert!(line.contains("max_graph_gap_ns=300"));
    assert!(line.contains("max_graph_gap_position=inter"));
    assert!(line.contains("max_graph_gap_after_pass_id=7"));
    assert!(line.contains("max_graph_gap_after_kind=composite"));
    assert!(line.contains("max_graph_gap_before_pass_id=8"));
    assert!(line.contains("max_graph_gap_before_kind=fragment"));
}

#[test]
fn composite_scene_replay_is_not_an_effect_pass_or_graph_gap_boundary() {
    let mut state = TimingState::active_for_test(6);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(1, RenderPassKind::Fragment, 64, None),
        100,
        200,
    );
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        2,
        22,
        composite_scene_replay_work(1),
        Some(composite_scene_replay_detail(1)),
        220,
        520,
    );
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(3, RenderPassKind::Composite, 128, None),
        600,
        700,
    );

    let record = resolve_test_total(&mut state, scope, 50, 1_000);

    assert_eq!(record.composite_scene_replay_gpu_ns, 300);
    assert_eq!(record.timed_passes, 2);
    assert_eq!(record.pass_timed_ns(), 200);
    assert_eq!(record.durations_ns[TimingCategory::Composite.index()], 100);
    assert_eq!(record.max_effect_pass.expect("effect max").pass_id, 1);
    assert_eq!(record.max_capture_pass, None);
    assert_eq!(record.graph_unattributed_ns(), 750);
    assert!(record.graph_gap_attribution_available);
    assert_eq!(record.max_graph_gap.duration_ns, 400);
    assert_eq!(record.max_graph_gap.after.expect("gap after").pass_id, 1);
    assert_eq!(record.max_graph_gap.before.expect("gap before").pass_id, 3);
}

#[test]
fn composite_scene_replay_max_keeps_exact_static_work_from_slowest_span() {
    let mut state = TimingState::active_for_test(5);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let first_work = composite_scene_replay_work(1);
    let second_work = composite_scene_replay_work(20);
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        7,
        70,
        first_work,
        Some(composite_scene_replay_detail(1)),
        100,
        140,
    );
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        8,
        80,
        second_work,
        Some(composite_scene_replay_detail(20)),
        200,
        400,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);
    let max = record
        .max_composite_scene_replay
        .expect("max composite scene replay");

    assert_eq!(max.owner_pass_id, 8);
    assert_eq!(max.owner_instance_id, 80);
    assert_eq!(max.command_start, second_work.command_start);
    assert_eq!(max.command_end, second_work.command_end);
    assert_eq!(max.command_count, second_work.command_count);
    assert_eq!(max.scene_commands_total, second_work.scene_commands_total);
    assert_eq!(max.active_work_rects, second_work.active_work_rects);
    assert_eq!(max.active_work_pixels, second_work.active_work_pixels);
    assert_eq!(max.command_region_pairs, second_work.command_region_pairs);
    assert_eq!(max.scene_scan_pairs, second_work.scene_scan_pairs);
    assert_eq!(
        max.pending_checkpoint_requirements,
        second_work.pending_checkpoint_requirements
    );
}

#[test]
fn composite_scene_replay_max_keeps_exact_execution_detail_from_slowest_span() {
    let mut state = TimingState::active_for_test(5);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let first_detail = composite_scene_replay_detail(1);
    let second_detail = composite_scene_replay_detail(20);
    let first = state
        .begin_composite_scene_replay(scope, 7, 70, composite_scene_replay_work(1))
        .expect("first replay slot");
    assert!(state.finish(first));
    let second = state
        .begin_composite_scene_replay(scope, 8, 80, composite_scene_replay_work(20))
        .expect("second replay slot");
    assert!(state.finish(second));

    assert!(state.attach_composite_scene_replay_execution_detail(first, Some(first_detail)));
    assert!(state.attach_composite_scene_replay_execution_detail(second, Some(second_detail)));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(matches!(
        state.poll_front(true, Some((200, 400))),
        PollOutcome::Ready { record: None, .. }
    ));

    let record = resolve_test_total(&mut state, scope, 50, 500);
    let max = record
        .max_composite_scene_replay
        .expect("max composite scene replay");
    assert_eq!(max.host_cpu_ns, second_detail.host_cpu_ns);
    assert_eq!(max.commands_considered, second_detail.commands_considered);
    assert_eq!(max.commands_executed, second_detail.commands_executed);
    assert_eq!(max.draw_calls, second_detail.draw_calls);
    assert_eq!(max.texture_binds, second_detail.texture_binds);
    assert_eq!(max.scene_vbo_uploads, second_detail.scene_vbo_uploads);
    assert_eq!(
        max.scene_vbo_upload_bytes,
        second_detail.scene_vbo_upload_bytes
    );
}

#[test]
fn composite_scene_replay_slot_reuse_rejects_stale_generation_detail() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let first = state
        .begin_composite_scene_replay(scope, 7, 70, composite_scene_replay_work(1))
        .expect("first replay slot");
    assert!(state.finish(first));
    assert_eq!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready {
            duration_ns: Some(40),
            record: None,
        }
    );
    let second = state
        .begin_composite_scene_replay(scope, 8, 80, composite_scene_replay_work(20))
        .expect("recycled replay slot");
    assert_ne!(first, second);
    assert!(state.finish(second));
    assert!(!state.attach_composite_scene_replay_execution_detail(
        first,
        Some(composite_scene_replay_detail(1))
    ));
    assert!(state.attach_composite_scene_replay_execution_detail(
        second,
        Some(composite_scene_replay_detail(20))
    ));
    assert!(matches!(
        state.poll_front(true, Some((200, 400))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut state, scope, 50, 500);
    assert_eq!(record.composite_scene_replay_resolved_spans, 2);
    assert!(!record.composite_scene_replay_timing_available);
}

#[test]
fn composite_scene_replay_scopes_with_same_frame_id_stay_separate() {
    let mut state = TimingState::active_for_test(4);
    let first_scope = state.begin_scope(Some(120)).expect("first scope");
    let first_replay = state
        .begin_composite_scene_replay(first_scope, 7, 70, composite_scene_replay_work(1))
        .expect("first replay");
    assert!(state.finish(first_replay));
    let second_scope = state.begin_scope(Some(120)).expect("second scope");
    let second_replay = state
        .begin_composite_scene_replay(second_scope, 8, 80, composite_scene_replay_work(20))
        .expect("second replay");
    assert!(state.finish(second_replay));
    assert!(state.attach_composite_scene_replay_execution_detail(
        first_replay,
        Some(composite_scene_replay_detail(1))
    ));
    assert!(state.attach_composite_scene_replay_execution_detail(
        second_replay,
        Some(composite_scene_replay_detail(20))
    ));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(matches!(
        state.poll_front(true, Some((200, 400))),
        PollOutcome::Ready { record: None, .. }
    ));

    assert!(state.finish(first_scope.total));
    assert!(state.finish(second_scope.total));
    let first_record = match state.poll_front(true, Some((50, 500))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected first scope outcome: {outcome:?}"),
    };
    let second_record = match state.poll_front(true, Some((60, 600))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected second scope outcome: {outcome:?}"),
    };
    assert_ne!(first_record.scope_id, second_record.scope_id);
    assert_eq!(
        first_record
            .max_composite_scene_replay
            .expect("first max")
            .owner_pass_id,
        7
    );
    assert_eq!(
        second_record
            .max_composite_scene_replay
            .expect("second max")
            .owner_pass_id,
        8
    );
}

#[test]
fn composite_scene_replay_drop_makes_only_replay_summary_unavailable() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    assert!(
        state
            .begin_composite_scene_replay(scope, 8, 80, composite_scene_replay_work(1))
            .is_none()
    );
    assert!(state.finish(pass));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert_eq!(record.composite_scene_replay_expected_spans, 1);
    assert_eq!(record.composite_scene_replay_resolved_spans, 0);
    assert!(!record.composite_scene_replay_timing_available);
    assert_eq!(record.timed_passes, 1);
    assert_eq!(record.durations_ns[TimingCategory::Composite.index()], 40);
    assert!(record.graph_gap_attribution_available);
}

#[test]
fn composite_scene_replay_invalid_timestamp_does_not_corrupt_passes() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    assert!(state.finish(pass));
    let replay = state
        .begin_composite_scene_replay(scope, 8, 80, composite_scene_replay_work(1))
        .expect("replay slot");
    assert!(state.finish(replay));
    assert!(state.attach_composite_scene_replay_execution_detail(
        replay,
        Some(composite_scene_replay_detail(1))
    ));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert_eq!(
        state.poll_front(true, Some((300, 200))),
        PollOutcome::Invalid
    );
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((50, 500))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    assert_eq!(record.composite_scene_replay_expected_spans, 1);
    assert_eq!(record.composite_scene_replay_resolved_spans, 0);
    assert!(!record.composite_scene_replay_timing_available);
    assert_eq!(record.timed_passes, 1);
    assert_eq!(record.pass_timed_ns(), 40);
    assert_eq!(record.dropped_passes, 0);
    assert!(record.graph_gap_attribution_available);
}

#[test]
fn composite_scene_replay_missing_detail_is_not_complete_evidence() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        7,
        70,
        composite_scene_replay_work(1),
        None,
        100,
        140,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert_eq!(record.composite_scene_replay_expected_spans, 1);
    assert_eq!(record.composite_scene_replay_resolved_spans, 1);
    assert!(!record.composite_scene_replay_timing_available);
    assert_eq!(record.composite_scene_replay_gpu_ns, 40);
    assert_eq!(record.composite_scene_replay_host_cpu_ns, 0);
    assert_eq!(record.max_composite_scene_replay, None);
}

#[test]
fn composite_scene_replay_no_work_is_complete_with_zero_totals() {
    let mut state = TimingState::active_for_test(1);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert!(record.composite_scene_replay_timing_available);
    assert_eq!(record.composite_scene_replay_expected_spans, 0);
    assert_eq!(record.composite_scene_replay_resolved_spans, 0);
    assert_eq!(record.composite_scene_replay_gpu_ns, 0);
    assert_eq!(
        record
            .max_composite_scene_replay
            .map_or(0, |replay| replay.duration_ns),
        0
    );
}

#[test]
fn composite_scene_replay_availability_requires_complete_span_coverage() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let record = resolve_test_total(&mut state, scope, 50, 500);
    assert!(record.composite_scene_replay_timing_available);
    assert_eq!(record.composite_scene_replay_expected_spans, 0);
    assert_eq!(record.composite_scene_replay_resolved_spans, 0);

    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        7,
        70,
        composite_scene_replay_work(1),
        Some(composite_scene_replay_detail(1)),
        100,
        140,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);
    assert!(record.composite_scene_replay_timing_available);
    assert_eq!(record.composite_scene_replay_expected_spans, 1);
    assert_eq!(record.composite_scene_replay_resolved_spans, 1);

    let mut state = TimingState::active_for_test(1);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let aggregate = state.aggregates.first_mut().expect("scope aggregate");
    aggregate.composite_scene_replay.expected_spans = 2;
    aggregate.composite_scene_replay.resolved_spans = 1;
    let record = resolve_test_total(&mut state, scope, 50, 500);
    assert!(!record.composite_scene_replay_timing_available);
    assert_eq!(record.composite_scene_replay_expected_spans, 2);
    assert_eq!(record.composite_scene_replay_resolved_spans, 1);

    let mut state = TimingState::active_for_test(1);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let aggregate = state.aggregates.first_mut().expect("scope aggregate");
    aggregate.composite_scene_replay.timing_available = false;
    aggregate.composite_scene_replay.expected_spans = 2;
    aggregate.composite_scene_replay.resolved_spans = 2;
    let record = resolve_test_total(&mut state, scope, 50, 500);
    assert!(!record.composite_scene_replay_timing_available);
    assert_eq!(record.composite_scene_replay_expected_spans, 2);
    assert_eq!(record.composite_scene_replay_resolved_spans, 2);
}

#[test]
fn composite_scene_replay_aggregates_saturating_totals() {
    let mut state = TimingState::active_for_test(5);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        7,
        70,
        composite_scene_replay_work(1),
        Some(composite_scene_replay_detail(1)),
        100,
        140,
    );
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        8,
        80,
        composite_scene_replay_work(20),
        Some(composite_scene_replay_detail(20)),
        200,
        400,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);
    let first_work = composite_scene_replay_work(1);
    let second_work = composite_scene_replay_work(20);
    let first_detail = composite_scene_replay_detail(1);
    let second_detail = composite_scene_replay_detail(20);

    assert_eq!(record.composite_scene_replay_gpu_ns, 240);
    assert_eq!(
        record.composite_scene_replay_host_cpu_ns,
        first_detail.host_cpu_ns + second_detail.host_cpu_ns
    );
    assert_eq!(
        record.composite_scene_replay_scene_scan_pairs,
        first_work.scene_scan_pairs + second_work.scene_scan_pairs
    );
    assert_eq!(
        record.composite_scene_replay_commands_executed,
        first_detail.commands_executed + second_detail.commands_executed
    );
    assert_eq!(
        record.composite_scene_replay_draw_calls,
        first_detail.draw_calls + second_detail.draw_calls
    );
    assert_eq!(
        record.composite_scene_replay_texture_binds,
        first_detail.texture_binds + second_detail.texture_binds
    );
}

#[test]
fn composite_scene_replay_equal_duration_keeps_first_resolved_winner() {
    let mut state = TimingState::active_for_test(5);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        7,
        70,
        composite_scene_replay_work(1),
        Some(composite_scene_replay_detail(1)),
        100,
        200,
    );
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        8,
        80,
        composite_scene_replay_work(20),
        Some(composite_scene_replay_detail(20)),
        300,
        400,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert_eq!(
        record
            .max_composite_scene_replay
            .expect("max replay")
            .owner_pass_id,
        7
    );
}

#[test]
fn composite_scene_replay_formatter_emits_each_key_once() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        7,
        70,
        composite_scene_replay_work(1),
        Some(composite_scene_replay_detail(1)),
        100,
        140,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);
    let line = format_gpu_timing_line(&record);
    for key in [
        "composite_scene_replay_timing_available",
        "composite_scene_replay_expected_spans",
        "composite_scene_replay_resolved_spans",
        "composite_scene_replay_gpu_ns",
        "composite_scene_replay_host_cpu_ns",
        "composite_scene_replay_scene_scan_pairs",
        "composite_scene_replay_commands_executed",
        "composite_scene_replay_draw_calls",
        "composite_scene_replay_texture_binds",
        "max_composite_scene_replay_gpu_ns",
        "max_composite_scene_replay_pass_id",
        "max_composite_scene_replay_instance_id",
        "max_composite_scene_replay_command_start",
        "max_composite_scene_replay_command_end",
        "max_composite_scene_replay_command_count",
        "max_composite_scene_replay_scene_commands",
        "max_composite_scene_replay_active_work_rects",
        "max_composite_scene_replay_active_work_pixels",
        "max_composite_scene_replay_command_region_pairs",
        "max_composite_scene_replay_scene_scan_pairs",
        "max_composite_scene_replay_pending_checkpoints",
        "max_composite_scene_replay_host_cpu_ns",
        "max_composite_scene_replay_commands_considered",
        "max_composite_scene_replay_commands_executed",
        "max_composite_scene_replay_draw_calls",
        "max_composite_scene_replay_texture_binds",
        "max_composite_scene_replay_scene_vbo_uploads",
        "max_composite_scene_replay_scene_vbo_upload_bytes",
    ] {
        assert_eq!(
            line.split_whitespace()
                .filter(|field| field.starts_with(&format!("{key}=")))
                .count(),
            1,
            "{key}"
        );
    }
    assert!(line.contains("composite_scene_replay_timing_available=1"));
    assert!(line.contains("max_composite_scene_replay_pass_id=7"));
}

#[test]
fn composite_scene_replay_disabled_timing_does_not_allocate() {
    let mut state = TimingState::disabled();
    let scope = GraphTimingScope {
        scope_id: 1,
        total: SpanToken {
            slot: 0,
            generation: 1,
        },
        frame_id: Some(120),
        host_start: None,
    };

    assert!(
        state
            .begin_composite_scene_replay(scope, 7, 70, composite_scene_replay_work(1))
            .is_none()
    );
    assert_eq!(state.pending_span_count(), 0);
    assert_eq!(state.dropped_spans(), 0);
}

#[test]
fn checkpoint_scene_replay_disabled_timing_does_not_allocate() {
    let mut state = TimingState::disabled();
    let scope = GraphTimingScope {
        scope_id: 1,
        total: SpanToken {
            slot: 0,
            generation: 1,
        },
        frame_id: Some(120),
        host_start: None,
    };

    assert!(
        state
            .begin_checkpoint_scene_replay(
                scope,
                7,
                70,
                RenderPassKind::SceneCapture,
                1,
                checkpoint_scene_replay_work(1),
            )
            .is_none()
    );
    assert_eq!(state.pending_span_count(), 0);
    assert_eq!(state.dropped_spans(), 0);
}

#[test]
fn checkpoint_scene_replay_no_work_is_complete_with_zero_totals() {
    let mut state = TimingState::active_for_test(1);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert!(record.checkpoint_scene_replay_timing_available);
    assert_eq!(record.checkpoint_scene_replay_expected_spans, 0);
    assert_eq!(record.checkpoint_scene_replay_resolved_spans, 0);
    assert_eq!(record.checkpoint_scene_replay_gpu_ns, 0);
    assert_eq!(record.max_checkpoint_scene_replay, None);
}

#[test]
fn checkpoint_scene_replay_aggregates_and_keeps_one_exact_max_record() {
    let mut state = TimingState::active_for_test(8);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let first_work = checkpoint_scene_replay_work(1);
    let second_work = checkpoint_scene_replay_work(20);
    let first_detail = checkpoint_scene_replay_detail(1);
    let second_detail = checkpoint_scene_replay_detail(20);
    resolve_test_checkpoint_scene_replay(
        &mut state,
        scope,
        7,
        70,
        RenderPassKind::SceneCapture,
        2,
        first_work,
        Some(first_detail),
        100,
        140,
    );
    resolve_test_checkpoint_scene_replay(
        &mut state,
        scope,
        8,
        80,
        RenderPassKind::SurfaceCapture,
        3,
        second_work,
        Some(second_detail),
        200,
        300,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert!(record.checkpoint_scene_replay_timing_available);
    assert_eq!(record.checkpoint_scene_replay_expected_spans, 2);
    assert_eq!(record.checkpoint_scene_replay_resolved_spans, 2);
    assert_eq!(record.checkpoint_scene_replay_gpu_ns, 140);
    assert_eq!(
        record.checkpoint_scene_replay_host_cpu_ns,
        first_detail.host_cpu_ns + second_detail.host_cpu_ns
    );
    assert_eq!(
        record.checkpoint_scene_replay_scene_scan_pairs,
        first_work.scene_scan_pairs + second_work.scene_scan_pairs
    );
    assert_eq!(
        record.checkpoint_scene_replay_commands_executed,
        first_detail.commands_executed + second_detail.commands_executed
    );
    assert_eq!(
        record.checkpoint_scene_replay_draw_calls,
        first_detail.draw_calls + second_detail.draw_calls
    );
    assert_eq!(
        record.checkpoint_scene_replay_texture_binds,
        first_detail.texture_binds + second_detail.texture_binds
    );
    let max = record
        .max_checkpoint_scene_replay
        .expect("slowest checkpoint replay");
    assert_eq!(max.duration_ns, 100);
    assert_eq!(max.owner_pass_id, 8);
    assert_eq!(max.owner_instance_id, 80);
    assert_eq!(max.kind, RenderPassKind::SurfaceCapture);
    assert_eq!(max.checkpoint_count, 3);
    assert_eq!(max.command_start, second_work.command_start);
    assert_eq!(max.command_end, second_work.command_end);
    assert_eq!(max.command_count, second_work.command_count);
    assert_eq!(max.scene_commands_total, second_work.scene_commands_total);
    assert_eq!(max.active_work_rects, second_work.active_work_rects);
    assert_eq!(max.active_work_pixels, second_work.active_work_pixels);
    assert_eq!(max.command_region_pairs, second_work.command_region_pairs);
    assert_eq!(max.scene_scan_pairs, second_work.scene_scan_pairs);
    assert_eq!(
        max.pending_checkpoint_requirements,
        second_work.pending_checkpoint_requirements
    );
    assert_eq!(max.host_cpu_ns, second_detail.host_cpu_ns);
    assert_eq!(max.commands_considered, second_detail.commands_considered);
    assert_eq!(max.commands_executed, second_detail.commands_executed);
    assert_eq!(max.draw_calls, second_detail.draw_calls);
    assert_eq!(max.texture_binds, second_detail.texture_binds);
    assert_eq!(max.scene_vbo_uploads, second_detail.scene_vbo_uploads);
    assert_eq!(
        max.scene_vbo_upload_bytes,
        second_detail.scene_vbo_upload_bytes
    );
    assert_eq!(record.timed_passes, 0);
    assert_eq!(record.pass_timed_ns(), 0);
    assert_eq!(record.graph_unattributed_ns(), record.total_ns);
    assert_eq!(record.max_effect_pass, None);
    assert_eq!(record.max_capture_pass, None);
    assert_eq!(record.scene_capture_passes, 0);
    assert_eq!(record.surface_capture_passes, 0);
    assert_eq!(record.checkpoint_capture_passes, 0);
}

#[test]
fn checkpoint_scene_replay_equal_duration_keeps_first_resolved_winner() {
    let mut state = TimingState::active_for_test(5);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_checkpoint_scene_replay(
        &mut state,
        scope,
        7,
        70,
        RenderPassKind::SceneCapture,
        1,
        checkpoint_scene_replay_work(1),
        Some(checkpoint_scene_replay_detail(1)),
        100,
        200,
    );
    resolve_test_checkpoint_scene_replay(
        &mut state,
        scope,
        8,
        80,
        RenderPassKind::SurfaceCapture,
        2,
        checkpoint_scene_replay_work(20),
        Some(checkpoint_scene_replay_detail(20)),
        300,
        400,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert_eq!(
        record
            .max_checkpoint_scene_replay
            .expect("max replay")
            .owner_pass_id,
        7
    );
}

#[test]
fn checkpoint_scene_replay_aggregate_sums_saturate() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let mut first_work = checkpoint_scene_replay_work(1);
    first_work.scene_scan_pairs = usize::MAX;
    let mut first_detail = checkpoint_scene_replay_detail(1);
    first_detail.host_cpu_ns = u64::MAX;
    first_detail.commands_executed = usize::MAX;
    first_detail.draw_calls = usize::MAX;
    first_detail.texture_binds = usize::MAX;
    let second_work = checkpoint_scene_replay_work(20);
    let mut second_detail = checkpoint_scene_replay_detail(20);
    second_detail.host_cpu_ns = 1;
    second_detail.commands_executed = 1;
    second_detail.draw_calls = 1;
    second_detail.texture_binds = 1;

    resolve_test_checkpoint_scene_replay(
        &mut state,
        scope,
        7,
        70,
        RenderPassKind::SceneCapture,
        1,
        first_work,
        Some(first_detail),
        0,
        u64::MAX,
    );
    resolve_test_checkpoint_scene_replay(
        &mut state,
        scope,
        8,
        80,
        RenderPassKind::SurfaceCapture,
        2,
        second_work,
        Some(second_detail),
        0,
        2,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert_eq!(record.checkpoint_scene_replay_gpu_ns, u64::MAX);
    assert_eq!(record.checkpoint_scene_replay_host_cpu_ns, u64::MAX);
    assert_eq!(record.checkpoint_scene_replay_scene_scan_pairs, usize::MAX);
    assert_eq!(record.checkpoint_scene_replay_commands_executed, usize::MAX);
    assert_eq!(record.checkpoint_scene_replay_draw_calls, usize::MAX);
    assert_eq!(record.checkpoint_scene_replay_texture_binds, usize::MAX);
}

#[test]
fn checkpoint_scene_replay_failures_do_not_invalidate_pass_timing() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    let composite = state
        .begin_composite_scene_replay(scope, 9, 90, composite_scene_replay_work(1))
        .expect("composite replay slot");
    assert!(state.finish(pass));
    assert!(state.finish(composite));
    assert!(state.attach_composite_scene_replay_execution_detail(
        composite,
        Some(composite_scene_replay_detail(1))
    ));
    assert!(
        state
            .begin_checkpoint_scene_replay(
                scope,
                8,
                80,
                RenderPassKind::SceneCapture,
                1,
                checkpoint_scene_replay_work(1),
            )
            .is_none()
    );
    assert!(state.finish(scope.total));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(matches!(
        state.poll_front(true, Some((150, 210))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = match state.poll_front(true, Some((50, 500))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected total outcome: {outcome:?}"),
    };

    assert_eq!(record.checkpoint_scene_replay_expected_spans, 1);
    assert_eq!(record.checkpoint_scene_replay_resolved_spans, 0);
    assert!(!record.checkpoint_scene_replay_timing_available);
    assert_eq!(record.dropped_passes, 0);
    assert_eq!(record.timed_passes, 1);
    assert_eq!(record.durations_ns[TimingCategory::Composite.index()], 40);
    assert_eq!(record.graph_unattributed_ns(), record.total_ns - 40);
    assert!(record.graph_gap_attribution_available);
    assert!(record.composite_scene_replay_timing_available);
    assert_eq!(record.composite_scene_replay_expected_spans, 1);
    assert_eq!(record.composite_scene_replay_resolved_spans, 1);
    assert_eq!(record.composite_scene_replay_gpu_ns, 60);
}

#[test]
fn checkpoint_scene_replay_invalid_timestamp_only_invalidates_checkpoint_evidence() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(7, RenderPassKind::Composite, 64, None),
        100,
        140,
    );
    let replay = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("checkpoint replay slot");
    assert!(state.finish(replay));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        replay,
        Some(checkpoint_scene_replay_detail(1))
    ));
    assert_eq!(
        state.poll_front(true, Some((300, 200))),
        PollOutcome::Invalid
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert_eq!(record.checkpoint_scene_replay_expected_spans, 1);
    assert_eq!(record.checkpoint_scene_replay_resolved_spans, 0);
    assert!(!record.checkpoint_scene_replay_timing_available);
    assert_eq!(record.dropped_passes, 0);
    assert_eq!(record.timed_passes, 1);
    assert_eq!(record.pass_timed_ns(), 40);
    assert!(record.graph_gap_attribution_available);
    assert!(record.composite_scene_replay_timing_available);
}

#[test]
fn checkpoint_scene_replay_missing_detail_only_invalidates_checkpoint_evidence() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_checkpoint_scene_replay(
        &mut state,
        scope,
        8,
        80,
        RenderPassKind::SurfaceCapture,
        2,
        checkpoint_scene_replay_work(1),
        None,
        100,
        140,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert_eq!(record.checkpoint_scene_replay_expected_spans, 1);
    assert_eq!(record.checkpoint_scene_replay_resolved_spans, 1);
    assert_eq!(record.checkpoint_scene_replay_gpu_ns, 40);
    assert_eq!(record.checkpoint_scene_replay_host_cpu_ns, 0);
    assert_eq!(record.max_checkpoint_scene_replay, None);
    assert!(!record.checkpoint_scene_replay_timing_available);
    assert!(record.composite_scene_replay_timing_available);
    assert_eq!(record.dropped_passes, 0);
    assert_eq!(record.timed_passes, 0);
    assert!(!record.graph_residual_attribution_available);
}

#[test]
fn checkpoint_scene_replay_stale_token_cannot_attach_after_slot_reuse() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let stale = state
        .begin_checkpoint_scene_replay(
            scope,
            7,
            70,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("first replay slot");
    assert!(state.finish(stale));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        stale,
        Some(checkpoint_scene_replay_detail(1))
    ));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    let current = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SurfaceCapture,
            2,
            checkpoint_scene_replay_work(20),
        )
        .expect("recycled replay slot");

    assert!(!state.attach_checkpoint_scene_replay_execution_detail(
        stale,
        Some(checkpoint_scene_replay_detail(99))
    ));
    assert!(state.finish(current));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        current,
        Some(checkpoint_scene_replay_detail(20))
    ));
    assert!(matches!(
        state.poll_front(true, Some((200, 300))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut state, scope, 50, 500);
    assert_eq!(record.checkpoint_scene_replay_resolved_spans, 2);
    assert_eq!(
        record
            .max_checkpoint_scene_replay
            .expect("max replay")
            .owner_pass_id,
        8
    );
}

#[test]
fn checkpoint_scene_replay_same_frame_scopes_do_not_cross_contaminate() {
    let mut state = TimingState::active_for_test(8);
    let first = state.begin_scope(Some(120)).expect("first scope");
    let second = state.begin_scope(Some(120)).expect("second scope");
    resolve_test_checkpoint_scene_replay(
        &mut state,
        first,
        7,
        70,
        RenderPassKind::SceneCapture,
        1,
        checkpoint_scene_replay_work(1),
        Some(checkpoint_scene_replay_detail(1)),
        100,
        140,
    );
    resolve_test_checkpoint_scene_replay(
        &mut state,
        second,
        8,
        80,
        RenderPassKind::SurfaceCapture,
        2,
        checkpoint_scene_replay_work(20),
        Some(checkpoint_scene_replay_detail(20)),
        200,
        300,
    );
    let first_record = resolve_test_total(&mut state, first, 50, 500);
    let second_record = resolve_test_total(&mut state, second, 50, 500);

    assert_ne!(first_record.scope_id, second_record.scope_id);
    assert_eq!(first_record.frame_id, second_record.frame_id);
    assert_eq!(first_record.checkpoint_scene_replay_gpu_ns, 40);
    assert_eq!(second_record.checkpoint_scene_replay_gpu_ns, 100);
    assert_eq!(
        first_record
            .max_checkpoint_scene_replay
            .expect("first max")
            .owner_pass_id,
        7
    );
    assert_eq!(
        second_record
            .max_checkpoint_scene_replay
            .expect("second max")
            .owner_pass_id,
        8
    );
}

#[test]
fn graph_residual_subtracts_complete_non_overlapping_scene_replays_only() {
    let mut state = TimingState::active_for_test(8);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(7, RenderPassKind::SceneCapture, 64, None),
        200,
        300,
    );
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        8,
        80,
        composite_scene_replay_work(1),
        Some(composite_scene_replay_detail(1)),
        350,
        450,
    );
    resolve_test_checkpoint_scene_replay(
        &mut state,
        scope,
        9,
        90,
        RenderPassKind::SurfaceCapture,
        2,
        checkpoint_scene_replay_work(1),
        Some(checkpoint_scene_replay_detail(1)),
        500,
        700,
    );
    let record = resolve_test_total(&mut state, scope, 100, 1_000);

    assert!(record.graph_residual_attribution_available);
    assert_eq!(record.pass_timed_ns(), 100);
    assert_eq!(record.graph_unattributed_ns(), 800);
    assert_eq!(record.composite_scene_replay_gpu_ns, 100);
    assert_eq!(record.checkpoint_scene_replay_gpu_ns, 200);
    assert_eq!(record.scene_replay_attributed_ns, 300);
    assert_eq!(record.graph_residual_unattributed_ns, 500);
    assert_eq!(
        record.graph_residual_unattributed_ns,
        record.graph_unattributed_ns() - record.scene_replay_attributed_ns
    );
    assert_eq!(record.timed_passes, 1);
    assert_eq!(
        record.durations_ns[TimingCategory::SceneCapture.index()],
        100
    );
    assert_eq!(record.max_graph_gap.position, GraphGapPosition::Post);
    assert_eq!(record.max_graph_gap.duration_ns, 700);
}

#[test]
fn graph_residual_is_unavailable_when_either_replay_summary_is_incomplete() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let checkpoint = state
        .begin_checkpoint_scene_replay(
            scope,
            7,
            70,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("checkpoint replay slot");
    assert!(state.finish(checkpoint));
    assert!(!state.attach_checkpoint_scene_replay_execution_detail(checkpoint, None));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    let checkpoint_incomplete = resolve_test_total(&mut state, scope, 50, 500);
    assert!(checkpoint_incomplete.composite_scene_replay_timing_available);
    assert!(!checkpoint_incomplete.checkpoint_scene_replay_timing_available);
    assert!(!checkpoint_incomplete.graph_residual_attribution_available);
    assert_eq!(checkpoint_incomplete.scene_replay_attributed_ns, 0);
    assert_eq!(checkpoint_incomplete.graph_residual_unattributed_ns, 0);

    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(121)).expect("scope slot");
    resolve_test_composite_scene_replay(
        &mut state,
        scope,
        8,
        80,
        composite_scene_replay_work(1),
        None,
        100,
        140,
    );
    let composite_incomplete = resolve_test_total(&mut state, scope, 50, 500);
    assert!(!composite_incomplete.composite_scene_replay_timing_available);
    assert!(composite_incomplete.checkpoint_scene_replay_timing_available);
    assert!(!composite_incomplete.graph_residual_attribution_available);
    assert_eq!(composite_incomplete.scene_replay_attributed_ns, 0);
    assert_eq!(composite_incomplete.graph_residual_unattributed_ns, 0);
}

#[test]
fn graph_residual_is_unavailable_when_effect_pass_timing_is_incomplete() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    assert!(state.finish(pass));
    assert_eq!(
        state.poll_front(true, Some((300, 200))),
        PollOutcome::Invalid
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);

    assert_eq!(record.dropped_passes, 1);
    assert!(record.composite_scene_replay_timing_available);
    assert!(record.checkpoint_scene_replay_timing_available);
    assert!(!record.graph_residual_attribution_available);
    assert_eq!(record.scene_replay_attributed_ns, 0);
    assert_eq!(record.graph_residual_unattributed_ns, 0);
}

#[test]
fn checkpoint_scene_replay_formatter_emits_each_required_key_once() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_checkpoint_scene_replay(
        &mut state,
        scope,
        7,
        70,
        RenderPassKind::SceneCapture,
        2,
        checkpoint_scene_replay_work(1),
        Some(checkpoint_scene_replay_detail(1)),
        100,
        140,
    );
    let record = resolve_test_total(&mut state, scope, 50, 500);
    let line = format_gpu_timing_line(&record);
    for key in [
        "checkpoint_scene_replay_timing_available",
        "checkpoint_scene_replay_expected_spans",
        "checkpoint_scene_replay_resolved_spans",
        "checkpoint_scene_replay_gpu_ns",
        "checkpoint_scene_replay_host_cpu_ns",
        "checkpoint_scene_replay_scene_scan_pairs",
        "checkpoint_scene_replay_commands_executed",
        "checkpoint_scene_replay_draw_calls",
        "checkpoint_scene_replay_texture_binds",
        "max_checkpoint_scene_replay_gpu_ns",
        "max_checkpoint_scene_replay_pass_id",
        "max_checkpoint_scene_replay_instance_id",
        "max_checkpoint_scene_replay_kind",
        "max_checkpoint_scene_replay_checkpoint_count",
        "max_checkpoint_scene_replay_command_start",
        "max_checkpoint_scene_replay_command_end",
        "max_checkpoint_scene_replay_command_count",
        "max_checkpoint_scene_replay_scene_commands",
        "max_checkpoint_scene_replay_active_work_rects",
        "max_checkpoint_scene_replay_active_work_pixels",
        "max_checkpoint_scene_replay_command_region_pairs",
        "max_checkpoint_scene_replay_scene_scan_pairs",
        "max_checkpoint_scene_replay_pending_checkpoints",
        "max_checkpoint_scene_replay_host_cpu_ns",
        "max_checkpoint_scene_replay_commands_considered",
        "max_checkpoint_scene_replay_commands_executed",
        "max_checkpoint_scene_replay_draw_calls",
        "max_checkpoint_scene_replay_texture_binds",
        "max_checkpoint_scene_replay_scene_vbo_uploads",
        "max_checkpoint_scene_replay_scene_vbo_upload_bytes",
        "graph_residual_attribution_available",
        "scene_replay_attributed_ns",
        "graph_residual_unattributed_ns",
    ] {
        assert_eq!(
            line.split_whitespace()
                .filter(|field| field.starts_with(&format!("{key}=")))
                .count(),
            1,
            "{key}"
        );
    }
    assert!(line.contains("checkpoint_scene_replay_timing_available=1"));
    assert!(line.contains("max_checkpoint_scene_replay_kind=scene"));
    assert!(line.contains("max_checkpoint_scene_replay_checkpoint_count=2"));
}
