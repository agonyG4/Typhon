use super::*;

#[test]
fn scene_replay_capacity_proof_includes_total_pass_and_replay_spans() {
    assert_eq!(CURRENT_PASSES_PER_BLUR_INSTANCE, 6);
    assert_eq!(
        MAX_CHECKPOINT_SCENE_REPLAY_SPANS_PER_GRAPH_SCOPE,
        MAX_EFFECT_INSTANCES_PER_OUTPUT.saturating_sub(1)
    );
    assert_eq!(
        EXPECTED_TIMING_SPANS_PER_GRAPH_SCOPE,
        1 + MAX_EFFECT_INSTANCES_PER_OUTPUT
            * (CURRENT_PASSES_PER_BLUR_INSTANCE + COMPOSITE_SCENE_REPLAY_SPANS_PER_INSTANCE)
            + MAX_CHECKPOINT_SCENE_REPLAY_SPANS_PER_GRAPH_SCOPE
    );
    assert_eq!(
        EXPECTED_TIMING_SPANS,
        EXPECTED_IN_FLIGHT_GRAPH_SCOPES * EXPECTED_TIMING_SPANS_PER_GRAPH_SCOPE
    );
    assert_eq!(
        TIMING_SPAN_POOL_CAPACITY,
        EXPECTED_TIMING_SPANS + TIMING_SPAN_BACKLOG_RESERVE
    );
    assert!(EXPECTED_TIMING_SPANS <= TIMING_SPAN_POOL_CAPACITY);
    assert_eq!(TIMING_QUERY_OBJECT_CAPACITY, TIMING_SPAN_POOL_CAPACITY * 2);
}

#[test]
fn checkpoint_replay_command_capacity_preserves_the_base_backlog_reserve() {
    assert_eq!(MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE, 128);
    let base_expected = EXPECTED_IN_FLIGHT_GRAPH_SCOPES * EXPECTED_TIMING_SPANS_PER_GRAPH_SCOPE;
    let command_expected =
        EXPECTED_IN_FLIGHT_GRAPH_SCOPES * MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE;
    let diagnostic_expected = base_expected + command_expected;

    assert_eq!(base_expected, EXPECTED_TIMING_SPANS);
    assert_eq!(command_expected, 256);
    assert_eq!(diagnostic_expected, DIAGNOSTIC_EXPECTED_TIMING_SPANS);
    assert_eq!(TIMING_SPAN_POOL_CAPACITY, 2304);
    assert_eq!(TIMING_QUERY_OBJECT_CAPACITY, 4608);
    assert_eq!(DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY, 2560);
    assert_eq!(
        query_object_capacity(DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY),
        Some(5120)
    );
    assert_eq!(TIMING_SPAN_BACKLOG_RESERVE, 256);
    assert!(
        DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY - DIAGNOSTIC_EXPECTED_TIMING_SPANS
            >= TIMING_SPAN_BACKLOG_RESERVE
    );
    assert_eq!(query_object_capacity(usize::MAX), None);
}

#[test]
fn checkpoint_replay_command_budget_is_bounded_and_scope_local() {
    let mut state = TimingState::active_for_test(8);
    let first_scope = state.begin_scope(Some(120)).expect("first scope");
    let second_scope = state.begin_scope(Some(120)).expect("second scope");
    assert!(state.set_stall_diagnostics_enabled(first_scope, true));
    assert!(state.set_stall_diagnostics_enabled(second_scope, true));
    let slots_before_reservation = state.free_slot_count();

    assert!(state.reserve_checkpoint_replay_command_budget(
        first_scope,
        MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE - 1,
    ));
    assert!(state.reserve_checkpoint_replay_command_budget(first_scope, 1));
    assert!(!state.reserve_checkpoint_replay_command_budget(first_scope, 1));
    assert!(state.reserve_checkpoint_replay_command_budget(
        second_scope,
        MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE,
    ));

    let first = state
        .aggregates
        .iter()
        .find(|aggregate| aggregate.scope_id == first_scope.scope_id)
        .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_ref())
        .expect("first command aggregate");
    assert!(!first.timing_available);
    assert!(first.budget_exhausted);
    assert_eq!(
        first.budget_reserved,
        MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE
    );
    assert_eq!(first.expected_spans, 0);
    let second = state
        .aggregates
        .iter()
        .find(|aggregate| aggregate.scope_id == second_scope.scope_id)
        .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_ref())
        .expect("second command aggregate");
    assert!(second.timing_available);
    assert!(!second.budget_exhausted);
    assert_eq!(
        second.budget_reserved,
        MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE
    );
    assert_eq!(state.free_slot_count(), slots_before_reservation);
}

#[test]
fn checkpoint_replay_command_group_sums_exactly_and_publishes_after_total() {
    let mut state = TimingState::active_for_test(8);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, true));
    let parent = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("parent replay");
    assert!(state.reserve_checkpoint_replay_command_budget(scope, 2));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: parent }, 2);
    let host_a = CheckpointReplayCommandHostTiming {
        total_host_cpu_ns: 9,
        execute_host_cpu_ns: 5,
        begin_query_submit_host_cpu_ns: 2,
        end_query_submit_host_cpu_ns: 2,
    };
    let host_b = CheckpointReplayCommandHostTiming {
        total_host_cpu_ns: 10,
        execute_host_cpu_ns: 6,
        begin_query_submit_host_cpu_ns: 2,
        end_query_submit_host_cpu_ns: 2,
    };
    let mut first = checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Surface);
    first.draw_calls = 2;
    first.surface = Some(SurfaceDrawDiagnosticIdentity {
        surface_id: 44,
        generation: 7,
        commit_sequence: 19,
        buffer_id: 901,
        buffer_source: SurfaceBufferSourceDiagnostic::Dmabuf,
        buffer_width: 1920,
        buffer_height: 1080,
        render_backend: SurfaceRenderBackendDiagnostic::NativeWayland,
        dmabuf_fourcc: Some(0x3432_5241),
        dmabuf_plane_count: 1,
        dmabuf_plane0_modifier: Some(0),
    });
    first.resource = Some(ResourceSurfaceDiagnosticIdentity {
        resource_present: true,
        resource_egl_image_backed: true,
        resource_generation: 7,
        resource_dmabuf_backed: true,
        resource_dmabuf_buffer_id: 901,
        resource_shm_synced_commit: None,
    });
    first.surface_resource_buffer_match = ReplayCommandBufferMatch::Match;
    let mut second = checkpoint_command_metadata(4, ReplayCommandLayerIdentity::SolidRgba);
    second.draw_calls = 1;
    resolve_test_checkpoint_command(&mut state, &mut context, first, (100, 140), host_a);
    assert!(state.completed_checkpoint_replay_command_events.is_empty());
    resolve_test_checkpoint_command(&mut state, &mut context, second, (150, 190), host_b);
    assert!(state.completed_checkpoint_replay_command_events.is_empty());

    assert!(state.finish(parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((50, 450))),
        PollOutcome::Ready {
            duration_ns: Some(400),
            record: None,
        }
    ));
    let record = resolve_test_total(&mut state, scope, 0, 1_000);

    assert!(record.checkpoint_replay_command_timing_enabled);
    assert!(record.checkpoint_replay_command_timing_available);
    assert_eq!(record.checkpoint_replay_command_expected_spans, 2);
    assert_eq!(record.checkpoint_replay_command_resolved_spans, 2);
    assert_eq!(record.checkpoint_replay_command_gpu_ns, 80);
    assert_eq!(record.checkpoint_replay_command_host_cpu_ns, 19);
    assert!(record.checkpoint_replay_command_residual_available);
    assert_eq!(record.checkpoint_replay_command_residual_ns, 320);
    assert!(record.checkpoint_scene_replay_timing_available);
    assert_eq!(record.scene_replay_attributed_ns, 400);
    assert_eq!(record.graph_residual_unattributed_ns, 600);
    assert_eq!(record.timed_passes, 0);
    assert_eq!(record.pass_timed_ns(), 0);
    let maximum = record
        .max_checkpoint_replay_command
        .expect("one exact maximum command");
    assert_eq!(maximum.event.metadata.command_index, 3);
    assert_eq!(maximum.event.metadata.surface, first.surface);
    assert_eq!(maximum.event.metadata.resource, first.resource);
    assert_eq!(maximum.event.draw_calls, 2);
    let events = state
        .completed_checkpoint_replay_command_events
        .pop_front()
        .expect("complete scope events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].metadata.command_index, 3);
    assert_eq!(events[1].metadata.command_index, 4);
    let command_line = format_checkpoint_replay_command_event(events[0]);
    for key in [
        "event",
        "frame_id",
        "scope",
        "owner_pass_id",
        "owner_instance_id",
        "owner_kind",
        "checkpoint_count",
        "command_index",
        "layer",
        "sampling",
        "planned_clips",
        "draw_calls",
        "vertex_count",
        "surface_id",
        "surface_generation",
        "commit_sequence",
        "buffer_id",
        "buffer_source",
        "buffer_width",
        "buffer_height",
        "render_backend",
        "dmabuf_fourcc",
        "dmabuf_plane_count",
        "dmabuf_plane0_modifier",
        "resource_present",
        "resource_egl_image_backed",
        "resource_generation",
        "resource_dmabuf_backed",
        "resource_dmabuf_buffer_id",
        "resource_shm_synced_commit",
        "surface_resource_buffer_match",
        "gpu_ns",
        "host_cpu_ns",
        "execute_host_cpu_ns",
        "begin_query_submit_host_cpu_ns",
        "end_query_submit_host_cpu_ns",
    ] {
        assert_eq!(
            command_line
                .split_whitespace()
                .filter_map(|field| field.split_once('='))
                .filter(|(field_key, _)| *field_key == key)
                .count(),
            1,
            "{key}"
        );
    }
    assert!(command_line.contains("layer=surface"));
    assert!(command_line.contains("buffer_source=dmabuf"));
    assert!(command_line.contains("resource_shm_synced_commit=none"));
    assert!(command_line.contains("surface_resource_buffer_match=match"));
}

#[test]
fn checkpoint_replay_command_timing_disabled_without_stall_diagnostics() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, false));
    let slots_before = state.free_slot_count();
    assert!(!state.reserve_checkpoint_replay_command_budget(scope, 1));
    assert_eq!(state.free_slot_count(), slots_before);
    assert!(
        state
            .aggregates
            .iter()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
            .unwrap()
            .checkpoint_replay_commands
            .is_none()
    );
}

#[test]
fn checkpoint_command_invalid_timestamp_keeps_parent_evidence_valid() {
    let mut state = TimingState::active_for_test(5);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, true));
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(7, RenderPassKind::Composite, 1, None),
        50,
        60,
    );
    let parent = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("parent replay");
    assert!(state.reserve_checkpoint_replay_command_budget(scope, 1));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: parent }, 1);
    let token = state
        .begin_checkpoint_replay_command(
            &mut context,
            checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Solid),
        )
        .expect("command slot");
    assert!(state.finish(token));
    assert!(state.attach_checkpoint_replay_command_execution_detail(
        token,
        1,
        CheckpointReplayCommandHostTiming {
            total_host_cpu_ns: 20,
            execute_host_cpu_ns: 10,
            begin_query_submit_host_cpu_ns: 5,
            end_query_submit_host_cpu_ns: 5,
        },
    ));
    assert_eq!(
        state.poll_front(true, Some((400, 300))),
        PollOutcome::Invalid
    );
    assert!(state.finish(parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((100, 500))),
        PollOutcome::Ready { record: None, .. }
    ));
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(9, RenderPassKind::Composite, 1, None),
        600,
        610,
    );
    let record = resolve_test_total(&mut state, scope, 0, 1_000);
    assert!(record.checkpoint_scene_replay_timing_available);
    assert!(!record.checkpoint_replay_command_timing_available);
    assert_eq!(record.checkpoint_replay_command_resolved_spans, 0);
    assert_eq!(record.timed_passes, 2);
    assert!(record.graph_gap_attribution_available);
}

#[test]
fn checkpoint_command_child_sum_larger_than_parent_has_no_residual() {
    let mut state = TimingState::active_for_test(5);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, true));
    let parent = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("parent replay");
    assert!(state.reserve_checkpoint_replay_command_budget(scope, 1));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: parent }, 1);
    resolve_test_checkpoint_command(
        &mut state,
        &mut context,
        checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Solid),
        (100, 300),
        CheckpointReplayCommandHostTiming {
            total_host_cpu_ns: 10,
            execute_host_cpu_ns: 6,
            begin_query_submit_host_cpu_ns: 2,
            end_query_submit_host_cpu_ns: 2,
        },
    );
    assert!(state.finish(parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((50, 150))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut state, scope, 0, 500);
    assert!(record.checkpoint_replay_command_timing_available);
    assert!(!record.checkpoint_replay_command_residual_available);
    assert_eq!(record.checkpoint_replay_command_residual_ns, 0);
}

#[test]
fn checkpoint_command_spans_do_not_create_pass_boundaries_or_double_subtract() {
    let mut state = TimingState::active_for_test(7);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, true));
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(7, RenderPassKind::Composite, 1, None),
        100,
        110,
    );
    let parent = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("parent replay");
    assert!(state.reserve_checkpoint_replay_command_budget(scope, 1));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: parent }, 1);
    resolve_test_checkpoint_command(
        &mut state,
        &mut context,
        checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Solid),
        (120, 125),
        CheckpointReplayCommandHostTiming {
            total_host_cpu_ns: 10,
            execute_host_cpu_ns: 6,
            begin_query_submit_host_cpu_ns: 2,
            end_query_submit_host_cpu_ns: 2,
        },
    );
    assert!(state.finish(parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((110, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(9, RenderPassKind::Composite, 1, None),
        200,
        210,
    );
    let record = resolve_test_total(&mut state, scope, 50, 220);

    assert_eq!(record.timed_passes, 2);
    assert_eq!(record.pass_timed_ns(), 20);
    assert_eq!(record.checkpoint_scene_replay_gpu_ns, 30);
    assert_eq!(record.checkpoint_replay_command_gpu_ns, 5);
    assert_eq!(record.scene_replay_attributed_ns, 30);
    assert_eq!(record.graph_residual_unattributed_ns, 120);
    assert!(record.graph_gap_attribution_available);
    assert_eq!(record.max_graph_gap.duration_ns, 90);
    assert_eq!(
        record.max_graph_gap.after.map(|boundary| boundary.pass_id),
        Some(7)
    );
    assert_eq!(
        record.max_graph_gap.before.map(|boundary| boundary.pass_id),
        Some(9)
    );
}

#[test]
fn incomplete_checkpoint_command_group_publishes_no_events() {
    let mut state = TimingState::active_for_test(7);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, true));
    let parent = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("parent replay");
    assert!(state.reserve_checkpoint_replay_command_budget(scope, 2));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: parent }, 2);
    resolve_test_checkpoint_command(
        &mut state,
        &mut context,
        checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Solid),
        (100, 130),
        CheckpointReplayCommandHostTiming {
            total_host_cpu_ns: 10,
            execute_host_cpu_ns: 6,
            begin_query_submit_host_cpu_ns: 2,
            end_query_submit_host_cpu_ns: 2,
        },
    );
    let bad_command = state
        .begin_checkpoint_replay_command(
            &mut context,
            checkpoint_command_metadata(4, ReplayCommandLayerIdentity::SolidRgba),
        )
        .expect("second command slot");
    assert!(state.finish(bad_command));
    assert!(state.attach_checkpoint_replay_command_execution_detail(
        bad_command,
        1,
        CheckpointReplayCommandHostTiming {
            total_host_cpu_ns: 10,
            execute_host_cpu_ns: 6,
            begin_query_submit_host_cpu_ns: 2,
            end_query_submit_host_cpu_ns: 2,
        },
    ));
    assert_eq!(
        state.poll_front(true, Some((300, 200))),
        PollOutcome::Invalid
    );
    assert!(state.completed_checkpoint_replay_command_events.is_empty());
    assert!(state.finish(parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((50, 450))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut state, scope, 0, 1_000);
    assert!(record.checkpoint_scene_replay_timing_available);
    assert!(!record.checkpoint_replay_command_timing_available);
    assert_eq!(record.checkpoint_replay_command_expected_spans, 2);
    assert_eq!(record.checkpoint_replay_command_resolved_spans, 1);
    assert!(state.completed_checkpoint_replay_command_events.is_empty());
}

#[test]
fn later_checkpoint_command_budget_overflow_withholds_earlier_events() {
    let mut state = TimingState::active_for_test(8);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, true));

    let mut first_work = checkpoint_scene_replay_work(1);
    first_work.command_count = MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE - 1;
    let first_parent = state
        .begin_checkpoint_scene_replay(scope, 8, 80, RenderPassKind::SceneCapture, 1, first_work)
        .expect("first replay");
    assert!(state.reserve_checkpoint_replay_command_budget(scope, first_work.command_count,));
    let mut first_context = command_timing_context(
        scope,
        SceneReplayTimingSpan {
            token: first_parent,
        },
        first_work.command_count,
    );
    resolve_test_checkpoint_command(
        &mut state,
        &mut first_context,
        checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Solid),
        (100, 110),
        CheckpointReplayCommandHostTiming::default(),
    );
    assert!(state.finish(first_parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        first_parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((50, 150))),
        PollOutcome::Ready { record: None, .. }
    ));

    let mut second_work = checkpoint_scene_replay_work(2);
    second_work.command_count = 2;
    let second_parent = state
        .begin_checkpoint_scene_replay(scope, 8, 80, RenderPassKind::SceneCapture, 1, second_work)
        .expect("second replay");
    assert!(!state.reserve_checkpoint_replay_command_budget(scope, second_work.command_count,));
    assert!(state.finish(second_parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        second_parent,
        Some(checkpoint_scene_replay_detail(2)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((160, 200))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut state, scope, 0, 500);

    assert!(record.checkpoint_scene_replay_timing_available);
    assert!(!record.checkpoint_replay_command_timing_available);
    assert!(record.checkpoint_replay_command_budget_exhausted);
    assert_eq!(record.checkpoint_replay_command_budget_reserved, 127);
    assert_eq!(record.checkpoint_replay_command_expected_spans, 1);
    assert_eq!(record.checkpoint_replay_command_resolved_spans, 1);
    assert!(state.completed_checkpoint_replay_command_events.is_empty());
}

#[test]
fn checkpoint_replay_command_stale_token_cannot_attach_after_slot_reuse() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, true));
    let parent = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("parent replay");
    assert!(state.reserve_checkpoint_replay_command_budget(scope, 2));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: parent }, 2);
    let first = state
        .begin_checkpoint_replay_command(
            &mut context,
            checkpoint_command_metadata(11, ReplayCommandLayerIdentity::Solid),
        )
        .expect("first command");
    assert!(state.finish(first));
    assert!(state.attach_checkpoint_replay_command_execution_detail(
        first,
        1,
        CheckpointReplayCommandHostTiming::default(),
    ));
    assert!(matches!(
        state.poll_front(true, Some((100, 110))),
        PollOutcome::Ready { record: None, .. }
    ));
    let second = state
        .begin_checkpoint_replay_command(
            &mut context,
            checkpoint_command_metadata(12, ReplayCommandLayerIdentity::SolidRgba),
        )
        .expect("recycled command slot");
    assert_eq!(first.slot, second.slot);
    assert_ne!(first.generation, second.generation);
    assert!(state.finish(second));
    assert!(!state.attach_checkpoint_replay_command_execution_detail(
        first,
        99,
        CheckpointReplayCommandHostTiming::default(),
    ));
    assert!(state.attach_checkpoint_replay_command_execution_detail(
        second,
        1,
        CheckpointReplayCommandHostTiming::default(),
    ));
    assert!(matches!(
        state.poll_front(true, Some((120, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(state.finish(parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((50, 250))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut state, scope, 0, 300);
    assert!(record.checkpoint_replay_command_timing_available);
    assert_eq!(record.checkpoint_replay_command_expected_spans, 2);
    assert_eq!(record.checkpoint_replay_command_resolved_spans, 2);
    assert_eq!(
        record
            .max_checkpoint_replay_command
            .unwrap()
            .event
            .metadata
            .command_index,
        12
    );
}

#[test]
fn checkpoint_replay_commands_with_same_frame_id_stay_in_separate_scopes() {
    let mut state = TimingState::active_for_test(8);
    let first_scope = state.begin_scope(Some(120)).expect("first scope");
    let second_scope = state.begin_scope(Some(120)).expect("second scope");
    assert!(state.set_stall_diagnostics_enabled(first_scope, true));
    assert!(state.set_stall_diagnostics_enabled(second_scope, true));
    let first_parent = state
        .begin_checkpoint_scene_replay(
            first_scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("first parent");
    let second_parent = state
        .begin_checkpoint_scene_replay(
            second_scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("second parent");
    assert!(state.reserve_checkpoint_replay_command_budget(first_scope, 1));
    assert!(state.reserve_checkpoint_replay_command_budget(second_scope, 1));
    let mut first_context = command_timing_context(
        first_scope,
        SceneReplayTimingSpan {
            token: first_parent,
        },
        1,
    );
    let mut second_context = command_timing_context(
        second_scope,
        SceneReplayTimingSpan {
            token: second_parent,
        },
        1,
    );
    resolve_test_checkpoint_command(
        &mut state,
        &mut first_context,
        checkpoint_command_metadata(21, ReplayCommandLayerIdentity::Solid),
        (100, 110),
        CheckpointReplayCommandHostTiming::default(),
    );
    resolve_test_checkpoint_command(
        &mut state,
        &mut second_context,
        checkpoint_command_metadata(22, ReplayCommandLayerIdentity::SolidRgba),
        (200, 220),
        CheckpointReplayCommandHostTiming::default(),
    );
    assert!(state.finish(first_parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        first_parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(state.finish(second_parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        second_parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((50, 150))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(matches!(
        state.poll_front(true, Some((150, 250))),
        PollOutcome::Ready { record: None, .. }
    ));
    let first = resolve_test_total(&mut state, first_scope, 0, 300);
    let second = resolve_test_total(&mut state, second_scope, 0, 300);
    assert_ne!(first.scope_id, second.scope_id);
    assert_eq!(first.frame_id, second.frame_id);
    assert_eq!(first.checkpoint_replay_command_gpu_ns, 10);
    assert_eq!(second.checkpoint_replay_command_gpu_ns, 20);
    assert_eq!(
        first
            .max_checkpoint_replay_command
            .unwrap()
            .event
            .metadata
            .command_index,
        21
    );
    assert_eq!(
        second
            .max_checkpoint_replay_command
            .unwrap()
            .event
            .metadata
            .command_index,
        22
    );
}

#[test]
fn checkpoint_command_missing_surface_metadata_and_allocation_fail_closed() {
    let mut state = TimingState::active_for_test(5);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, true));
    let parent = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("parent replay");
    assert!(state.reserve_checkpoint_replay_command_budget(scope, 1));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: parent }, 1);
    let slots_before = state.free_slot_count();
    assert!(
        state
            .begin_checkpoint_replay_command(
                &mut context,
                checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Surface),
            )
            .is_none()
    );
    assert_eq!(state.free_slot_count(), slots_before);
    assert!(state.finish(parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((100, 200))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut state, scope, 0, 300);
    assert!(record.checkpoint_scene_replay_timing_available);
    assert!(!record.checkpoint_replay_command_timing_available);
    assert_eq!(record.checkpoint_replay_command_expected_spans, 0);
    assert!(state.completed_checkpoint_replay_command_events.is_empty());

    let mut exhausted = TimingState::active_for_test(2);
    let scope = exhausted.begin_scope(Some(121)).expect("scope");
    assert!(exhausted.set_stall_diagnostics_enabled(scope, true));
    let parent = exhausted
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("parent occupies second slot");
    assert!(exhausted.reserve_checkpoint_replay_command_budget(scope, 1));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: parent }, 1);
    assert!(
        exhausted
            .begin_checkpoint_replay_command(
                &mut context,
                checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Solid),
            )
            .is_none()
    );
    assert!(exhausted.finish(parent));
    assert!(exhausted.attach_checkpoint_scene_replay_execution_detail(
        parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        exhausted.poll_front(true, Some((100, 200))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut exhausted, scope, 0, 300);
    assert!(record.checkpoint_scene_replay_timing_available);
    assert!(!record.checkpoint_replay_command_timing_available);
    assert_eq!(record.dropped_passes, 0);
}

#[test]
fn checkpoint_command_missing_resolved_metadata_keeps_parent_evidence_valid() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope");
    assert!(state.set_stall_diagnostics_enabled(scope, true));
    let parent = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("checkpoint replay");
    assert!(state.reserve_checkpoint_replay_command_budget(scope, 1));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: parent }, 1);
    let command = state
        .begin_checkpoint_replay_command(
            &mut context,
            checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Solid),
        )
        .expect("command span");
    assert!(state.finish(command));
    assert!(state.attach_checkpoint_replay_command_execution_detail(
        command,
        1,
        CheckpointReplayCommandHostTiming::default(),
    ));
    let pending = state
        .pending
        .iter_mut()
        .find(|pending| pending.token == command)
        .expect("pending command span");
    pending.metadata.checkpoint_command = None;
    assert!(state.finish(parent));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        parent,
        Some(checkpoint_scene_replay_detail(1)),
    ));
    assert!(matches!(
        state.poll_front(true, Some((100, 110))),
        PollOutcome::Ready {
            duration_ns: Some(10),
            record: None,
        }
    ));
    assert!(matches!(
        state.poll_front(true, Some((50, 150))),
        PollOutcome::Ready { record: None, .. }
    ));
    let record = resolve_test_total(&mut state, scope, 0, 200);

    assert!(record.checkpoint_scene_replay_timing_available);
    assert!(!record.checkpoint_replay_command_timing_available);
    assert_eq!(record.checkpoint_replay_command_expected_spans, 1);
    assert_eq!(record.checkpoint_replay_command_resolved_spans, 0);
    assert!(state.completed_checkpoint_replay_command_events.is_empty());
}

#[test]
fn two_in_flight_maximal_scopes_fit_with_checkpoint_scene_replays() {
    let mut state = TimingState::active_for_test(TIMING_SPAN_POOL_CAPACITY);
    for frame in 0..EXPECTED_IN_FLIGHT_GRAPH_SCOPES {
        let scope = state.begin_scope(Some(frame as u64)).expect("scope slot");
        for instance in 0..MAX_EFFECT_INSTANCES_PER_OUTPUT {
            for pass_index in 0..CURRENT_PASSES_PER_BLUR_INSTANCE {
                let pass_id = 1 + (instance * CURRENT_PASSES_PER_BLUR_INSTANCE + pass_index) as u64;
                let pass = state
                    .begin_pass(
                        scope,
                        pass_metadata(pass_id, RenderPassKind::Fragment, 1, None),
                    )
                    .expect("built-in pass slot");
                assert!(state.finish(pass));
            }
            let owner_pass_id = 10_000 + instance as u64;
            let composite = state
                .begin_composite_scene_replay(
                    scope,
                    owner_pass_id,
                    instance as u64 + 1,
                    SceneReplayWork::default(),
                )
                .expect("composite replay slot");
            assert!(state.finish(composite));
            assert!(state.attach_composite_scene_replay_execution_detail(
                composite,
                Some(SceneReplayExecutionDetail::default())
            ));
            if instance > 0 {
                let checkpoint = state
                    .begin_checkpoint_scene_replay(
                        scope,
                        owner_pass_id + 20_000,
                        instance as u64 + 1,
                        RenderPassKind::SceneCapture,
                        1,
                        SceneReplayWork::default(),
                    )
                    .expect("checkpoint replay slot");
                assert!(state.finish(checkpoint));
                assert!(state.attach_checkpoint_scene_replay_execution_detail(
                    checkpoint,
                    Some(SceneReplayExecutionDetail::default())
                ));
            }
        }
        assert!(state.finish(scope.total));
    }

    assert_eq!(state.high_water, EXPECTED_TIMING_SPANS);
    assert_eq!(state.dropped_spans(), 0);
    assert_eq!(
        state.free_slot_count(),
        TIMING_SPAN_POOL_CAPACITY - EXPECTED_TIMING_SPANS
    );

    let mut timestamp_ns = 100u64;
    let mut records = Vec::new();
    let (collected, stopped_for_disjoint) = state.collect_ready_with(
        TIMING_SPAN_POOL_CAPACITY,
        |_| {
            let start_ns = timestamp_ns;
            timestamp_ns = timestamp_ns.saturating_add(2);
            QueryResolution::Ready((start_ns, start_ns.saturating_add(1)))
        },
        |record| records.push(*record),
    );
    assert!(!stopped_for_disjoint);
    assert_eq!(collected, EXPECTED_TIMING_SPANS);
    assert_eq!(records.len(), EXPECTED_IN_FLIGHT_GRAPH_SCOPES);
    assert!(records.iter().all(|record| {
        record.composite_scene_replay_expected_spans
            == MAX_EFFECT_INSTANCES_PER_OUTPUT * COMPOSITE_SCENE_REPLAY_SPANS_PER_INSTANCE
            && record.composite_scene_replay_resolved_spans
                == record.composite_scene_replay_expected_spans
            && record.checkpoint_scene_replay_expected_spans
                == MAX_CHECKPOINT_SCENE_REPLAY_SPANS_PER_GRAPH_SCOPE
            && record.checkpoint_scene_replay_resolved_spans
                == record.checkpoint_scene_replay_expected_spans
            && record.checkpoint_scene_replay_timing_available
            && record.composite_scene_replay_timing_available
    }));
    assert_eq!(state.dropped_spans(), 0);
    assert_eq!(state.free_slot_count(), TIMING_SPAN_POOL_CAPACITY);
}

#[test]
fn two_diagnostic_scopes_fit_base_and_full_command_budget() {
    let mut state = TimingState::active_for_test(DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY);
    for frame in 0..EXPECTED_IN_FLIGHT_GRAPH_SCOPES {
        let scope = state.begin_scope(Some(frame as u64)).expect("scope slot");
        assert!(state.set_stall_diagnostics_enabled(scope, true));
        for instance in 0..MAX_EFFECT_INSTANCES_PER_OUTPUT {
            for pass_index in 0..CURRENT_PASSES_PER_BLUR_INSTANCE {
                let pass_id = 1 + (instance * CURRENT_PASSES_PER_BLUR_INSTANCE + pass_index) as u64;
                let pass = state
                    .begin_pass(
                        scope,
                        pass_metadata(pass_id, RenderPassKind::Fragment, 1, None),
                    )
                    .expect("built-in pass slot");
                assert!(state.finish(pass));
            }
            let owner_pass_id = 10_000 + instance as u64;
            let composite = state
                .begin_composite_scene_replay(
                    scope,
                    owner_pass_id,
                    instance as u64 + 1,
                    SceneReplayWork::default(),
                )
                .expect("composite replay slot");
            assert!(state.finish(composite));
            assert!(state.attach_composite_scene_replay_execution_detail(
                composite,
                Some(SceneReplayExecutionDetail::default())
            ));
            if instance > 0 {
                let mut work = SceneReplayWork::default();
                if instance == 1 {
                    work.command_count = MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE;
                }
                let checkpoint = state
                    .begin_checkpoint_scene_replay(
                        scope,
                        owner_pass_id + 20_000,
                        instance as u64 + 1,
                        RenderPassKind::SceneCapture,
                        1,
                        work,
                    )
                    .expect("checkpoint replay slot");
                if instance == 1 {
                    assert!(
                        state.reserve_checkpoint_replay_command_budget(scope, work.command_count,)
                    );
                    let mut context = CheckpointReplayCommandTimingContext {
                        scope,
                        parent: SceneReplayTimingSpan { token: checkpoint },
                        owner_pass_id: owner_pass_id + 20_000,
                        owner_instance_id: instance as u64 + 1,
                        owner_kind: RenderPassKind::SceneCapture,
                        checkpoint_count: 1,
                        reserved_command_count: work.command_count,
                        opened_command_count: 0,
                    };
                    for command_index in 0..work.command_count {
                        let mut metadata = checkpoint_command_metadata(
                            command_index,
                            ReplayCommandLayerIdentity::Solid,
                        );
                        metadata.owner_pass_id = context.owner_pass_id;
                        metadata.owner_instance_id = context.owner_instance_id;
                        metadata.owner_kind = context.owner_kind;
                        metadata.checkpoint_count = context.checkpoint_count;
                        let command = state
                            .begin_checkpoint_replay_command(&mut context, metadata)
                            .expect("diagnostic command query slot");
                        assert!(state.finish(command));
                        assert!(state.attach_checkpoint_replay_command_execution_detail(
                            command,
                            1,
                            CheckpointReplayCommandHostTiming::default(),
                        ));
                    }
                }
                assert!(state.finish(checkpoint));
                assert!(state.attach_checkpoint_scene_replay_execution_detail(
                    checkpoint,
                    Some(SceneReplayExecutionDetail::default())
                ));
            }
        }
        assert!(state.finish(scope.total));
    }

    assert_eq!(state.high_water, DIAGNOSTIC_EXPECTED_TIMING_SPANS);
    assert_eq!(state.dropped_spans(), 0);
    assert_eq!(
        state.free_slot_count(),
        DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY - DIAGNOSTIC_EXPECTED_TIMING_SPANS
    );
    let mut timestamp_ns = 100u64;
    let mut records = Vec::new();
    let (collected, stopped_for_disjoint) = state.collect_ready_with(
        DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY,
        |_| {
            let start_ns = timestamp_ns;
            timestamp_ns = timestamp_ns.saturating_add(2);
            QueryResolution::Ready((start_ns, start_ns.saturating_add(1)))
        },
        |record| records.push(*record),
    );
    assert!(!stopped_for_disjoint);
    assert_eq!(collected, DIAGNOSTIC_EXPECTED_TIMING_SPANS);
    assert_eq!(records.len(), EXPECTED_IN_FLIGHT_GRAPH_SCOPES);
    assert!(records.iter().all(|record| {
        record.checkpoint_replay_command_timing_enabled
            && record.checkpoint_replay_command_timing_available
            && record.checkpoint_replay_command_expected_spans
                == MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE
            && record.checkpoint_replay_command_resolved_spans
                == MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE
            && record.checkpoint_replay_command_budget_reserved
                == MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE
            && record.checkpoint_scene_replay_timing_available
            && record.composite_scene_replay_timing_available
    }));
    assert_eq!(state.dropped_spans(), 0);
    assert_eq!(
        state.free_slot_count(),
        DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY
    );
    assert_eq!(state.completed_checkpoint_replay_command_events.len(), 2);
    assert!(
        state
            .completed_checkpoint_replay_command_events
            .iter()
            .all(|events| events.len() == MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE)
    );
}
