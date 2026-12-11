use super::*;

#[test]
fn graph_gap_pre_winner_has_no_after_boundary() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(7, RenderPassKind::Composite, 64, None),
        500,
        600,
    );
    let record = resolve_test_total(&mut state, scope, 100, 1_000);

    let line = format_gpu_timing_line(&record);
    assert!(line.contains("graph_gap_attribution_available=1"));
    assert!(line.contains("max_graph_gap_ns=400"));
    assert!(line.contains("max_graph_gap_position=pre"));
    assert!(line.contains("max_graph_gap_after_pass_id=0"));
    assert!(line.contains("max_graph_gap_after_instance_id=0"));
    assert!(line.contains("max_graph_gap_after_kind=none"));
    assert!(line.contains("max_graph_gap_after_capture_mode=none"));
    assert!(line.contains("max_graph_gap_after_checkpoint_count=0"));
    assert!(line.contains("max_graph_gap_before_pass_id=7"));
    assert!(line.contains("max_graph_gap_before_kind=composite"));
}

#[test]
fn graph_gap_post_winner_has_no_before_boundary() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(9, RenderPassKind::Mask, 64, None),
        200,
        300,
    );
    let record = resolve_test_total(&mut state, scope, 100, 1_000);

    let line = format_gpu_timing_line(&record);
    assert!(line.contains("graph_gap_attribution_available=1"));
    assert!(line.contains("max_graph_gap_ns=700"));
    assert!(line.contains("max_graph_gap_position=post"));
    assert!(line.contains("max_graph_gap_after_pass_id=9"));
    assert!(line.contains("max_graph_gap_after_instance_id=1"));
    assert!(line.contains("max_graph_gap_after_kind=mask"));
    assert!(line.contains("max_graph_gap_before_pass_id=0"));
    assert!(line.contains("max_graph_gap_before_instance_id=0"));
    assert!(line.contains("max_graph_gap_before_kind=none"));
    assert!(line.contains("max_graph_gap_before_capture_mode=none"));
    assert!(line.contains("max_graph_gap_before_checkpoint_count=0"));
}

#[test]
fn graph_gap_largest_inter_boundary_keeps_exact_capture_metadata() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let mut first = pass_metadata(
        10,
        RenderPassKind::SurfaceCapture,
        64,
        Some(capture_metadata(CaptureTimingMode::FramebufferBlit, 0)),
    );
    first.instance_id = Some(101);
    resolve_test_pass(&mut state, scope, first, 120, 180);

    let mut middle = pass_metadata(
        20,
        RenderPassKind::SceneCapture,
        64,
        Some(capture_metadata(CaptureTimingMode::Replay, 2)),
    );
    middle.instance_id = Some(202);
    resolve_test_pass(&mut state, scope, middle, 230, 290);

    let mut last = pass_metadata(30, RenderPassKind::Mask, 64, None);
    last.instance_id = Some(303);
    resolve_test_pass(&mut state, scope, last, 710, 770);
    let record = resolve_test_total(&mut state, scope, 100, 1_000);

    let line = format_gpu_timing_line(&record);
    assert!(line.contains("max_graph_gap_ns=420"));
    assert!(line.contains("max_graph_gap_position=inter"));
    assert!(line.contains("max_graph_gap_after_pass_id=20"));
    assert!(line.contains("max_graph_gap_after_instance_id=202"));
    assert!(line.contains("max_graph_gap_after_kind=scene"));
    assert!(line.contains("max_graph_gap_after_capture_mode=replay"));
    assert!(line.contains("max_graph_gap_after_checkpoint_count=2"));
    assert!(line.contains("max_graph_gap_before_pass_id=30"));
    assert!(line.contains("max_graph_gap_before_instance_id=303"));
    assert!(line.contains("max_graph_gap_before_kind=mask"));
    assert!(line.contains("max_graph_gap_before_capture_mode=none"));
    assert!(line.contains("max_graph_gap_before_checkpoint_count=0"));
}

#[test]
fn graph_gap_equal_intervals_keep_the_earliest_boundary() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(1, RenderPassKind::SurfaceCapture, 64, None),
        150,
        200,
    );
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(2, RenderPassKind::NormalizeInput, 64, None),
        300,
        350,
    );
    resolve_test_pass(
        &mut state,
        scope,
        pass_metadata(3, RenderPassKind::Fragment, 64, None),
        450,
        500,
    );
    let record = resolve_test_total(&mut state, scope, 100, 600);

    let line = format_gpu_timing_line(&record);
    assert!(line.contains("max_graph_gap_ns=100"));
    assert!(line.contains("max_graph_gap_position=inter"));
    assert!(line.contains("max_graph_gap_after_pass_id=1"));
    assert!(line.contains("max_graph_gap_before_pass_id=2"));
}

#[test]
fn graph_gap_scopes_with_same_frame_id_keep_separate_timeline_state() {
    let mut state = TimingState::active_for_test(4);
    let first = state.begin_scope(Some(120)).expect("first scope");
    let second = state.begin_scope(Some(120)).expect("second scope");
    resolve_test_pass(
        &mut state,
        first,
        pass_metadata(11, RenderPassKind::Composite, 64, None),
        200,
        300,
    );
    resolve_test_pass(
        &mut state,
        second,
        pass_metadata(22, RenderPassKind::Mask, 64, None),
        400,
        450,
    );
    let first_record = resolve_test_total(&mut state, first, 100, 500);
    let second_record = resolve_test_total(&mut state, second, 200, 900);

    assert_eq!(first_record.frame_id, second_record.frame_id);
    assert_ne!(first_record.scope_id, second_record.scope_id);
    let first_line = format_gpu_timing_line(&first_record);
    let second_line = format_gpu_timing_line(&second_record);
    assert!(first_line.contains("max_graph_gap_ns=200"));
    assert!(first_line.contains("max_graph_gap_position=post"));
    assert!(first_line.contains("max_graph_gap_after_pass_id=11"));
    assert!(second_line.contains("max_graph_gap_ns=450"));
    assert!(second_line.contains("max_graph_gap_position=post"));
    assert!(second_line.contains("max_graph_gap_after_pass_id=22"));
}

#[test]
fn graph_gap_slot_reuse_does_not_retain_previous_scope_boundary() {
    let mut state = TimingState::active_for_test(2);
    let first = state.begin_scope(Some(120)).expect("first scope");
    resolve_test_pass(
        &mut state,
        first,
        pass_metadata(7, RenderPassKind::Composite, 64, None),
        200,
        300,
    );
    resolve_test_pass(
        &mut state,
        first,
        pass_metadata(8, RenderPassKind::Fragment, 64, None),
        600,
        700,
    );
    let first_record = resolve_test_total(&mut state, first, 100, 1_000);

    let second = state.begin_scope(Some(120)).expect("reused-slot scope");
    resolve_test_pass(
        &mut state,
        second,
        pass_metadata(90, RenderPassKind::Mask, 64, None),
        700,
        800,
    );
    let second_record = resolve_test_total(&mut state, second, 600, 900);

    assert_ne!(first_record.scope_id, second_record.scope_id);
    let first_line = format_gpu_timing_line(&first_record);
    let second_line = format_gpu_timing_line(&second_record);
    assert!(first_line.contains("max_graph_gap_after_pass_id=7"));
    assert!(first_line.contains("max_graph_gap_before_pass_id=8"));
    assert!(second_line.contains("max_graph_gap_ns=100"));
    assert!(second_line.contains("max_graph_gap_position=pre"));
    assert!(second_line.contains("max_graph_gap_after_pass_id=0"));
    assert!(second_line.contains("max_graph_gap_before_pass_id=90"));
}

#[test]
fn graph_gap_unavailable_after_dropped_or_invalid_pass_spans() {
    let mut dropped_state = TimingState::active_for_test(1);
    let dropped_scope = dropped_state.begin_scope(Some(120)).expect("scope slot");
    assert!(
        dropped_state
            .begin_pass(
                dropped_scope,
                pass_metadata(7, RenderPassKind::Composite, 64, None),
            )
            .is_none()
    );
    let dropped = resolve_test_total(&mut dropped_state, dropped_scope, 100, 900);
    assert_eq!(dropped.total_ns, 800);
    assert_eq!(dropped.pass_timed_ns(), 0);
    assert_eq!(dropped.graph_unattributed_ns(), 800);
    let dropped_line = format_gpu_timing_line(&dropped);
    assert!(dropped_line.contains("graph_gap_attribution_available=0"));
    assert!(dropped_line.contains("max_graph_gap_ns=0"));
    assert!(dropped_line.contains("max_graph_gap_position=none"));

    let mut invalid_state = TimingState::active_for_test(2);
    let invalid_scope = invalid_state.begin_scope(Some(120)).expect("scope slot");
    let invalid_pass = invalid_state
        .begin_pass(
            invalid_scope,
            pass_metadata(8, RenderPassKind::Fragment, 64, None),
        )
        .expect("pass slot");
    assert!(invalid_state.finish(invalid_pass));
    assert_eq!(
        invalid_state.poll_front(true, Some((300, 200))),
        PollOutcome::Invalid
    );
    let invalid = resolve_test_total(&mut invalid_state, invalid_scope, 100, 900);
    assert_eq!(invalid.total_ns, 800);
    assert_eq!(invalid.pass_timed_ns(), 0);
    assert_eq!(invalid.dropped_passes, 1);
    let invalid_line = format_gpu_timing_line(&invalid);
    assert!(invalid_line.contains("graph_gap_attribution_available=0"));
    assert!(invalid_line.contains("max_graph_gap_ns=0"));
    assert!(invalid_line.contains("max_graph_gap_position=none"));
}

#[test]
fn graph_gap_unavailable_after_cross_span_ordering_violation() {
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
        pass_metadata(8, RenderPassKind::Mask, 64, None),
        250,
        350,
    );
    let record = resolve_test_total(&mut state, scope, 100, 900);

    assert_eq!(record.pass_timed_ns(), 200);
    assert_eq!(record.graph_unattributed_ns(), 600);
    let line = format_gpu_timing_line(&record);
    assert!(line.contains("graph_gap_attribution_available=0"));
    assert!(line.contains("max_graph_gap_ns=0"));
    assert!(line.contains("max_graph_gap_position=none"));
}

#[test]
fn graph_gap_unavailable_when_passes_fall_outside_total_or_no_pass_resolves() {
    let mut before_state = TimingState::active_for_test(2);
    let before_scope = before_state.begin_scope(Some(120)).expect("scope slot");
    resolve_test_pass(
        &mut before_state,
        before_scope,
        pass_metadata(7, RenderPassKind::Composite, 64, None),
        100,
        200,
    );
    let before = resolve_test_total(&mut before_state, before_scope, 150, 300);
    let before_line = format_gpu_timing_line(&before);
    assert!(before_line.contains("graph_gap_attribution_available=0"));
    assert!(before_line.contains("max_graph_gap_ns=0"));
    assert!(before_line.contains("max_graph_gap_position=none"));

    let mut after_state = TimingState::active_for_test(2);
    let after_scope = after_state.begin_scope(Some(121)).expect("scope slot");
    resolve_test_pass(
        &mut after_state,
        after_scope,
        pass_metadata(8, RenderPassKind::Fragment, 64, None),
        200,
        400,
    );
    let after = resolve_test_total(&mut after_state, after_scope, 100, 350);
    let after_line = format_gpu_timing_line(&after);
    assert!(after_line.contains("graph_gap_attribution_available=0"));
    assert!(after_line.contains("max_graph_gap_ns=0"));
    assert!(after_line.contains("max_graph_gap_position=none"));

    let mut empty_state = TimingState::active_for_test(1);
    let empty_scope = empty_state.begin_scope(Some(122)).expect("scope slot");
    let empty = resolve_test_total(&mut empty_state, empty_scope, 100, 900);
    assert_eq!(empty.total_ns, 800);
    assert_eq!(empty.pass_timed_ns(), 0);
    assert_eq!(empty.graph_unattributed_ns(), 800);
    let empty_line = format_gpu_timing_line(&empty);
    assert!(empty_line.contains("graph_gap_attribution_available=0"));
    assert!(empty_line.contains("max_graph_gap_ns=0"));
    assert!(empty_line.contains("max_graph_gap_position=none"));
}

#[test]
fn disjoint_removes_resolved_graph_gap_state_with_its_scope() {
    let mut state = TimingState::active_for_test(2);
    let invalidated = state.begin_scope(Some(120)).expect("invalidated scope");
    resolve_test_pass(
        &mut state,
        invalidated,
        pass_metadata(7, RenderPassKind::Composite, 64, None),
        200,
        300,
    );
    assert!(state.finish(invalidated.total));
    assert_eq!(state.invalidate_pending_for_test(), 1);
    assert_eq!(state.aggregate_count_for_test(), 0);
    assert_eq!(
        state.poll_front(true, Some((100, 1_000))),
        PollOutcome::Empty
    );

    let current = state.begin_scope(Some(120)).expect("current scope");
    resolve_test_pass(
        &mut state,
        current,
        pass_metadata(90, RenderPassKind::Mask, 64, None),
        700,
        800,
    );
    let record = resolve_test_total(&mut state, current, 600, 900);
    let line = format_gpu_timing_line(&record);
    assert!(line.contains("graph_gap_attribution_available=1"));
    assert!(line.contains("max_graph_gap_ns=100"));
    assert!(line.contains("max_graph_gap_position=pre"));
    assert!(line.contains("max_graph_gap_after_pass_id=0"));
    assert!(line.contains("max_graph_gap_before_pass_id=90"));
}

#[test]
fn disabled_timing_does_not_allocate_or_issue_query_work() {
    let mut state = TimingState::disabled();
    assert!(state.begin_scope(Some(120)).is_none());
    assert_eq!(state.query_slots(), 0);
}

#[test]
fn unsupported_timing_degrades_without_pending_work() {
    let profiler = EffectGpuProfiler::unsupported_for_test("timestamp-query-unavailable");
    assert_eq!(profiler.state_kind(), ProfilerStateKind::Unsupported);
    assert_eq!(profiler.pending_span_count_for_test(), 0);
}

#[test]
fn unavailable_end_query_is_not_read() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state.begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None));
    state.finish(pass.expect("pass slot"));
    assert_eq!(
        state.poll_front(false, Some((100, 140))),
        PollOutcome::NotReady
    );
    assert_eq!(state.read_count_for_test(), 0);
    assert_eq!(state.pending_span_count(), 1);
}

#[test]
fn ready_timestamps_publish_end_minus_start_and_recycle_pair() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    let free_before = state.free_slot_count();
    assert!(state.finish(pass));
    assert_eq!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready {
            duration_ns: Some(40),
            record: None,
        }
    );
    assert_eq!(state.free_slot_count(), free_before + 1);
}

#[test]
fn end_before_start_is_discarded_and_recycled() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    assert!(state.finish(pass));
    assert_eq!(
        state.poll_front(true, Some((140, 100))),
        PollOutcome::Invalid
    );
    assert_eq!(state.pending_span_count(), 0);
    assert_eq!(state.free_slot_count(), 1);
}

#[test]
fn double_finish_or_recycle_cannot_return_a_slot_twice() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    assert!(state.finish(pass));
    assert!(!state.finish(pass));
    assert_eq!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready {
            duration_ns: Some(40),
            record: None
        }
    );
    let free_after_recycle = state.free_slot_count();
    assert_eq!(state.poll_front(true, Some((100, 140))), PollOutcome::Empty);
    assert_eq!(state.free_slot_count(), free_after_recycle);
}

#[test]
fn pool_exhaustion_drops_only_the_new_timing_span() {
    let mut state = TimingState::active_for_test(1);
    let scope = state.begin_scope(Some(120)).expect("total slot");
    assert!(
        state
            .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None),)
            .is_none()
    );
    assert_eq!(state.dropped_spans(), 1);
    assert!(state.finish(scope.total));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready {
            duration_ns: Some(40),
            record: Some(_)
        }
    ));
}

#[test]
fn collector_drains_more_than_64_contiguously_ready_spans() {
    let mut state = TimingState::active_for_test(128);
    for frame_id in 0..128 {
        let scope = state.begin_scope(Some(frame_id)).expect("scope slot");
        assert!(state.finish(scope.total));
    }

    let mut resolved = 0;
    let capacity = state.query_slots();
    let (collected, stopped_for_disjoint) = state.collect_ready_with(
        capacity,
        |pending| {
            resolved += 1;
            QueryResolution::Ready((100, 140 + pending.metadata.frame_id.unwrap()))
        },
        |_| {},
    );

    assert_eq!(collected, 128);
    assert_eq!(resolved, 128);
    assert!(!stopped_for_disjoint);
    assert_eq!(state.pending_span_count(), 0);
}

#[test]
fn collector_drains_the_entire_timing_span_pool_capacity() {
    let capacity = TIMING_SPAN_POOL_CAPACITY;
    let mut state = TimingState::active_for_test(capacity);
    for frame_id in 0..capacity {
        let scope = state
            .begin_scope(Some(frame_id as u64))
            .expect("scope slot");
        assert!(state.finish(scope.total));
    }

    let mut resolved = 0;
    let (collected, stopped_for_disjoint) = state.collect_ready_with(
        capacity,
        |_| {
            resolved += 1;
            QueryResolution::Ready((100, 140))
        },
        |_| {},
    );

    assert_eq!(collected, capacity);
    assert_eq!(resolved, capacity);
    assert!(!stopped_for_disjoint);
    assert_eq!(state.pending_span_count(), 0);
    assert_eq!(state.free_slot_count(), capacity);
    assert_eq!(state.dropped_spans(), 0);
}

#[test]
fn collector_stops_at_the_oldest_unavailable_span_without_scanning_ahead() {
    let mut state = TimingState::active_for_test(4);
    for frame_id in 0..4 {
        let scope = state.begin_scope(Some(frame_id)).expect("scope slot");
        assert!(state.finish(scope.total));
    }

    let availability = [true, true, false, true];
    let mut inspected = 0;
    let mut result_reads = 0;
    let capacity = state.query_slots();
    let (collected, stopped_for_disjoint) = state.collect_ready_with(
        capacity,
        |_| {
            let available = availability[inspected];
            inspected += 1;
            if available {
                result_reads += 1;
                QueryResolution::Ready((100, 140))
            } else {
                QueryResolution::Unavailable
            }
        },
        |_| {},
    );

    assert_eq!(collected, 2);
    assert_eq!(inspected, 3);
    assert_eq!(result_reads, 2);
    assert!(!stopped_for_disjoint);
    assert_eq!(state.pending_span_count(), 2);
}

#[test]
fn sustained_79_span_frames_recover_after_a_two_frame_availability_delay() {
    const SPANS_PER_FRAME: usize = 79;
    const AVAILABILITY_DELAY_FRAMES: usize = 2;
    const FRAMES: usize = 40;

    let mut state = TimingState::active_for_test(TIMING_SPAN_POOL_CAPACITY);
    let mut frame_backlogs = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        let (collected, stopped_for_disjoint) = state.collect_ready_with(
            TIMING_SPAN_POOL_CAPACITY,
            |pending| {
                let produced_frame = pending.metadata.frame_id.unwrap() as usize;
                if frame.saturating_sub(produced_frame) >= AVAILABILITY_DELAY_FRAMES {
                    QueryResolution::Ready((100, 140))
                } else {
                    QueryResolution::Unavailable
                }
            },
            |_| {},
        );
        assert!(!stopped_for_disjoint);
        if frame >= AVAILABILITY_DELAY_FRAMES {
            assert_eq!(collected, SPANS_PER_FRAME);
        }

        for _ in 0..SPANS_PER_FRAME {
            let scope = state
                .begin_scope(Some(frame as u64))
                .expect("span pool remains available");
            assert!(state.finish(scope.total));
        }
        frame_backlogs.push(state.pending_span_count());
    }

    assert!(
        frame_backlogs[30..]
            .iter()
            .all(|backlog| *backlog == 2 * SPANS_PER_FRAME)
    );
    assert!(state.high_water <= AVAILABILITY_DELAY_FRAMES * SPANS_PER_FRAME);
    assert_eq!(state.dropped_spans(), 0);
    assert_eq!(
        state.free_slot_count(),
        TIMING_SPAN_POOL_CAPACITY - 2 * SPANS_PER_FRAME
    );
}

#[test]
fn multiple_frames_preserve_source_frame_ids() {
    let mut state = TimingState::active_for_test(4);
    let first = state.begin_scope(Some(120)).expect("first scope");
    let second = state.begin_scope(Some(121)).expect("second scope");
    assert!(state.finish(first.total));
    assert!(state.finish(second.total));
    let first_record = match state.poll_front(true, Some((100, 140))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected first outcome: {outcome:?}"),
    };
    let second_record = match state.poll_front(true, Some((200, 250))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected second outcome: {outcome:?}"),
    };
    assert_eq!(first_record.frame_id, Some(120));
    assert_eq!(second_record.frame_id, Some(121));
}

#[test]
fn multiple_scopes_in_one_frame_remain_distinct() {
    let mut state = TimingState::active_for_test(4);
    let first = state.begin_scope(Some(120)).expect("first scope");
    let second = state.begin_scope(Some(120)).expect("second scope");
    assert!(second.scope_id > first.scope_id);
}

#[test]
fn pass_categories_accumulate_in_correct_buckets() {
    let kinds = [
        RenderPassKind::SceneCapture,
        RenderPassKind::SurfaceCapture,
        RenderPassKind::NormalizeInput,
        RenderPassKind::DualKawaseDownsample,
        RenderPassKind::DualKawaseUpsample,
        RenderPassKind::Fragment,
        RenderPassKind::Blend,
        RenderPassKind::Mask,
        RenderPassKind::Composite,
        RenderPassKind::OutputPostProcess,
    ];
    let mut state = TimingState::active_for_test(kinds.len() + 1);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    for (index, kind) in kinds.into_iter().enumerate() {
        let pass = state
            .begin_pass(scope, pass_metadata(index as u64, kind, 64, None))
            .expect("pass slot");
        assert!(state.finish(pass));
    }
    for _ in 0..kinds.len() {
        assert!(matches!(
            state.poll_front(true, Some((100, 101))),
            PollOutcome::Ready {
                duration_ns: Some(1),
                record: None
            }
        ));
    }
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected total outcome: {outcome:?}"),
    };
    assert_eq!(record.timed_passes, kinds.len());
    assert!(record.durations_ns.iter().all(|duration| *duration == 1));
    assert!(record.pixels.iter().all(|pixels| *pixels == 64));
}

#[test]
fn capture_kind_aggregation_preserves_legacy_capture_totals() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let scene = state
        .begin_pass(
            scope,
            pass_metadata(
                7,
                RenderPassKind::SceneCapture,
                100,
                Some(capture_metadata(CaptureTimingMode::Replay, 0)),
            ),
        )
        .expect("scene capture slot");
    assert!(state.finish(scene));
    assert!(matches!(
        state.poll_front(true, Some((100, 112))),
        PollOutcome::Ready {
            duration_ns: Some(12),
            record: None
        }
    ));
    let surface = state
        .begin_pass(
            scope,
            pass_metadata(
                8,
                RenderPassKind::SurfaceCapture,
                200,
                Some(capture_metadata(CaptureTimingMode::FramebufferBlit, 0)),
            ),
        )
        .expect("surface capture slot");
    assert!(state.finish(surface));
    assert!(matches!(
        state.poll_front(true, Some((100, 130))),
        PollOutcome::Ready {
            duration_ns: Some(30),
            record: None
        }
    ));
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 260))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    assert_eq!(record.capture_ns(), 42);
    assert_eq!(
        record.capture_ns(),
        record.scene_capture_ns + record.surface_capture_ns
    );
    assert_eq!(
        record.capture_ns(),
        record.replay_capture_ns + record.framebuffer_capture_ns
    );
    assert!(record.checkpoint_capture_ns <= record.framebuffer_capture_ns);
    assert_eq!(record.scene_capture_ns, 12);
    assert_eq!(record.surface_capture_ns, 30);
    assert_eq!(record.scene_capture_passes, 1);
    assert_eq!(record.surface_capture_passes, 1);
    assert_eq!(record.scene_capture_pixels, 100);
    assert_eq!(record.surface_capture_pixels, 200);
}

#[test]
fn capture_execution_mode_aggregation_routes_distinct_samples() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    for (pass_id, mode, duration, pixels) in [
        (7, CaptureTimingMode::Replay, 11, 70),
        (8, CaptureTimingMode::FramebufferBlit, 23, 90),
    ] {
        let pass = state
            .begin_pass(
                scope,
                pass_metadata(
                    pass_id,
                    RenderPassKind::SceneCapture,
                    pixels,
                    Some(capture_metadata(mode, 0)),
                ),
            )
            .expect("capture slot");
        assert!(state.finish(pass));
        assert!(matches!(
            state.poll_front(true, Some((100, 100 + duration))),
            PollOutcome::Ready {
                duration_ns: Some(_),
                record: None
            }
        ));
    }
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    assert_eq!(record.replay_capture_ns, 11);
    assert_eq!(record.framebuffer_capture_ns, 23);
    assert_eq!(record.replay_capture_passes, 1);
    assert_eq!(record.framebuffer_capture_passes, 1);
    assert_eq!(record.replay_capture_pixels, 70);
    assert_eq!(record.framebuffer_capture_pixels, 90);
}

#[test]
fn checkpoint_capture_aggregation_uses_dependency_count() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    for (pass_id, checkpoint_count, duration, pixels) in [(7, 2, 17, 700), (8, 0, 19, 900)] {
        let pass = state
            .begin_pass(
                scope,
                pass_metadata(
                    pass_id,
                    RenderPassKind::SceneCapture,
                    pixels,
                    Some(capture_metadata(
                        CaptureTimingMode::FramebufferBlit,
                        checkpoint_count,
                    )),
                ),
            )
            .expect("capture slot");
        assert!(state.finish(pass));
        assert!(matches!(
            state.poll_front(true, Some((100, 100 + duration))),
            PollOutcome::Ready {
                duration_ns: Some(_),
                record: None
            }
        ));
    }
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    assert_eq!(record.checkpoint_capture_ns, 17);
    assert_eq!(record.checkpoint_capture_passes, 1);
    assert_eq!(record.checkpoint_capture_pixels, 700);
    assert_eq!(record.framebuffer_capture_ns, 36);
}

#[test]
fn max_capture_pass_keeps_the_longest_valid_capture_identity() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    for (pass_id, instance_id, kind, mode, duration, pixels, checkpoint_count) in [
        (
            7,
            11,
            RenderPassKind::SceneCapture,
            CaptureTimingMode::Replay,
            9,
            70,
            0,
        ),
        (
            8,
            12,
            RenderPassKind::SurfaceCapture,
            CaptureTimingMode::FramebufferBlit,
            31,
            90,
            3,
        ),
    ] {
        let mut metadata = pass_metadata(
            pass_id,
            kind,
            pixels,
            Some(capture_metadata(mode, checkpoint_count)),
        );
        metadata.instance_id = Some(instance_id);
        let pass = state.begin_pass(scope, metadata).expect("capture slot");
        assert!(state.finish(pass));
        assert!(matches!(
            state.poll_front(true, Some((100, 100 + duration))),
            PollOutcome::Ready {
                duration_ns: Some(_),
                record: None
            }
        ));
    }
    let non_capture = state
        .begin_pass(
            scope,
            pass_metadata(9, RenderPassKind::Composite, 900, None),
        )
        .expect("non-capture slot");
    assert!(state.finish(non_capture));
    assert!(matches!(
        state.poll_front(true, Some((100, 1_000))),
        PollOutcome::Ready {
            duration_ns: Some(900),
            record: None
        }
    ));
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };
    let max = record.max_capture_pass.expect("max capture pass");

    assert_eq!(max.duration_ns, 31);
    assert_eq!(max.pass_id, 8);
    assert_eq!(max.instance_id, 12);
    assert_eq!(max.kind, RenderPassKind::SurfaceCapture);
    assert_eq!(max.mode, CaptureTimingMode::FramebufferBlit);
    assert_eq!(max.effect_pixels, 90);
    assert_eq!(max.checkpoint_count, 3);
}

#[test]
fn effect_gpu_timing_slowest_non_capture_pass_has_independent_max_attribution() {
    let mut state = TimingState::active_for_test(5);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    for (
        pass_id,
        instance_id,
        kind,
        duration_ns,
        pixels,
        capture,
        damage_rect_count,
        damage_bbox_pixels,
        target_width,
        target_height,
    ) in [
        (
            7,
            11,
            RenderPassKind::SceneCapture,
            40,
            700,
            Some(capture_metadata(CaptureTimingMode::Replay, 0)),
            1,
            70_000,
            800,
            600,
        ),
        (
            8,
            12,
            RenderPassKind::DualKawaseDownsample,
            300,
            800,
            None,
            7,
            98_765,
            480,
            270,
        ),
        (
            9,
            13,
            RenderPassKind::DualKawaseUpsample,
            100,
            900,
            None,
            2,
            10_000,
            960,
            540,
        ),
        (
            10,
            14,
            RenderPassKind::Composite,
            80,
            1_000,
            None,
            3,
            6_400,
            1_920,
            1_080,
        ),
    ] {
        let mut metadata = pass_metadata(pass_id, kind, pixels, capture);
        metadata.instance_id = Some(instance_id);
        metadata.work.damage_rect_count = damage_rect_count;
        metadata.work.damage_bbox_pixels = damage_bbox_pixels;
        metadata.work.target_width = target_width;
        metadata.work.target_height = target_height;
        let pass = state.begin_pass(scope, metadata).expect("pass slot");
        assert!(state.finish(pass));
        assert!(matches!(
            state.poll_front(true, Some((100, 100 + duration_ns))),
            PollOutcome::Ready {
                duration_ns: Some(_),
                record: None
            }
        ));
    }
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((500, 1_000))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    let line = format_gpu_timing_line(&record);
    assert!(line.contains("max_effect_pass_ns=300"));
    assert!(line.contains("max_effect_pass_id=8"));
    assert!(line.contains("max_effect_instance_id=12"));
    assert!(line.contains("max_effect_kind=kawase_down"));
    assert!(line.contains("max_effect_pixels=800"));
    assert!(line.contains("max_effect_capture_mode=none"));
    assert!(line.contains("max_effect_damage_rects=7"));
    assert!(line.contains("max_effect_damage_bbox_pixels=98765"));
    assert!(line.contains("max_effect_target_width=480"));
    assert!(line.contains("max_effect_target_height=270"));
    assert!(line.contains("max_capture_pass_ns=40"));
}

#[test]
fn gpu_and_host_slowest_pass_attribution_stays_on_its_own_span() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    state.set_stall_diagnostics_enabled(scope, true);
    state.attach_graph_host_cpu_ns(scope, 900_000);

    for (pass_id, instance_id, kind, gpu_ns, host) in [
        (
            44,
            99,
            RenderPassKind::DualKawaseUpsample,
            18_000_000,
            EffectPassHostTiming {
                total_host_ns: 110_000,
                execute_host_ns: 90_000,
                begin_query_submit_host_ns: 10_000,
                end_query_submit_host_ns: 10_000,
            },
        ),
        (
            52,
            101,
            RenderPassKind::Fragment,
            300_000,
            EffectPassHostTiming {
                total_host_ns: 5_000_000,
                execute_host_ns: 4_600_000,
                begin_query_submit_host_ns: 200_000,
                end_query_submit_host_ns: 200_000,
            },
        ),
    ] {
        let mut metadata = pass_metadata(pass_id, kind, 64, None);
        metadata.instance_id = Some(instance_id);
        let pass = state.begin_pass(scope, metadata).expect("pass slot");
        assert!(state.finish(pass));
        assert!(state.attach_pass_host_timing(pass, host));
        assert!(matches!(
            state.poll_front(true, Some((100, 100 + gpu_ns))),
            PollOutcome::Ready {
                duration_ns: Some(_),
                record: None,
            }
        ));
    }

    let record = resolve_test_total(&mut state, scope, 50, 20_000_000);
    let gpu_max = record.max_effect_pass.expect("GPU-slowest pass");
    let host_max = record
        .diagnostics
        .max_host_effect_pass
        .expect("host-slowest pass");

    assert_eq!(gpu_max.pass_id, 44);
    assert_eq!(gpu_max.instance_id, 99);
    assert_eq!(gpu_max.duration_ns, 18_000_000);
    assert_eq!(
        gpu_max.host_timing,
        Some(EffectPassHostTiming {
            total_host_ns: 110_000,
            execute_host_ns: 90_000,
            begin_query_submit_host_ns: 10_000,
            end_query_submit_host_ns: 10_000,
        })
    );
    assert_eq!(host_max.pass_id, 52);
    assert_eq!(host_max.instance_id, 101);
    assert_eq!(host_max.kind, RenderPassKind::Fragment);
    assert_eq!(host_max.total_host_ns, 5_000_000);
    assert_eq!(host_max.gpu_duration_ns, 300_000);
    assert_eq!(record.diagnostics.effect_pass_host_cpu_ns, 5_110_000);
    assert_eq!(record.diagnostics.effect_graph_host_cpu_ns, 900_000);

    let line = format_gpu_timing_line(&record);
    assert!(line.contains("max_effect_pass_host_cpu_ns=110000"));
    assert!(line.contains("max_effect_pass_execute_host_cpu_ns=90000"));
    assert!(line.contains("max_host_effect_pass_id=52"));
    assert!(line.contains("max_host_effect_instance_id=101"));
    assert!(line.contains("max_host_effect_kind=fragment"));
    assert!(line.contains("max_host_effect_pass_kind=fragment"));
    assert!(line.contains("max_host_effect_pass_gpu_ns=300000"));
}

#[test]
fn gpu_residency_completion_history_uses_only_resolved_graph_ends() {
    let mut state = TimingState::active_for_test(3);
    state.residency_completions = Some(Box::default());
    let scope = state.begin_scope(Some(1)).unwrap();
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .unwrap();
    assert!(state.finish(pass));
    assert!(matches!(
        state.poll_front(true, Some((110, 120))),
        PollOutcome::Ready { .. }
    ));
    assert!(
        !state
            .residency_completions
            .as_ref()
            .unwrap()
            .contains(scope.scope_id)
    );
    assert!(state.finish(scope.total));
    assert_eq!(state.poll_front(false, None), PollOutcome::NotReady);
    assert!(
        !state
            .residency_completions
            .as_ref()
            .unwrap()
            .contains(scope.scope_id)
    );
    assert!(matches!(
        state.poll_front(true, Some((100, 130))),
        PollOutcome::Ready { .. }
    ));
    assert!(
        state
            .residency_completions
            .as_ref()
            .unwrap()
            .contains(scope.scope_id)
    );
    let invalid = state.begin_scope(Some(2)).unwrap();
    assert!(state.finish(invalid.total));
    assert_eq!(
        state.poll_front(true, Some((200, 100))),
        PollOutcome::Invalid
    );
    assert!(
        !state
            .residency_completions
            .as_ref()
            .unwrap()
            .contains(invalid.scope_id)
    );
    let precomputed = state
        .begin_scope_with_role(Some(3), TimingScopeRole::PrecomputedBuild)
        .unwrap();
    assert!(state.finish(precomputed.total));
    assert!(matches!(
        state.poll_front(true, Some((200, 300))),
        PollOutcome::Ready { .. }
    ));
    assert!(
        !state
            .residency_completions
            .as_ref()
            .unwrap()
            .contains(precomputed.scope_id)
    );
    state.invalidate_pending();
    assert_eq!(state.residency_completions.as_ref().unwrap().latest(), 0);
    assert!(
        !state
            .residency_completions
            .as_ref()
            .unwrap()
            .contains(scope.scope_id)
    );
}
