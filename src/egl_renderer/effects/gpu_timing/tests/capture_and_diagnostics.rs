use super::*;

#[test]
fn stall_diagnostics_require_both_exact_environment_switches() {
    let env = ProfilerEnvGuard::new();
    env.set(Some("1"), None);
    let timing_only = ProfilerConfig::from_environment();
    assert!(timing_only.gpu_timing_enabled);
    assert!(!timing_only.stall_diagnostics_enabled);
    assert_eq!(timing_only.span_pool_capacity(), TIMING_SPAN_POOL_CAPACITY);
    assert_eq!(
        query_object_capacity(timing_only.span_pool_capacity()),
        Some(TIMING_QUERY_OBJECT_CAPACITY)
    );
    assert!(
        pass_metadata(1, RenderPassKind::Composite, 1, None)
            .host_timing
            .is_none()
    );
    assert!(!GpuTimingDiagnosticsRecord::default().enabled);

    let _queryiv_lock = QUERYIV_TEST_LOCK.lock().unwrap();
    reset_queryiv_calls();
    let gl = test_gl_context();
    let mut query_symbol_loads = 0;
    let profiler = EffectGpuProfiler::new(&gl, |name| {
        query_symbol_loads += 1;
        (name == "glGetQueryiv").then_some(fake_core_get_queryiv as *const c_void)
    });
    assert_eq!(profiler.state_kind(), ProfilerStateKind::Active);
    assert_eq!(
        profiler.allocated_query_count_for_test(),
        TIMING_QUERY_OBJECT_CAPACITY
    );
    assert_eq!(query_symbol_loads, 2);
    assert_eq!(CORE_QUERYIV_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(EXT_QUERYIV_CALLS.load(Ordering::Relaxed), 0);
    let ProfilerState::Active(active) = &profiler.state else {
        unreachable!("timing-only configuration stays active")
    };
    assert!(!active.stall_diagnostics_enabled);
    assert!(!active.gpu_memory_info_available);

    let mut extension_probes = 0;
    assert!(!discover_gpu_memory_info_support(
        timing_only.stall_diagnostics_enabled,
        || {
            extension_probes += 1;
            true
        },
    ));
    assert_eq!(extension_probes, 0);
    let mut memory_queries = 0;
    GpuMemoryInfoTracker::default().sample(false, |_| {
        memory_queries += 1;
        0
    });
    assert_eq!(memory_queries, 0);

    env.set(None, Some("1"));
    let diagnostics_without_timing = ProfilerConfig::from_environment();
    assert!(!diagnostics_without_timing.gpu_timing_enabled);
    assert!(!diagnostics_without_timing.stall_diagnostics_enabled);
    let gl = test_gl_context();
    let mut timing_functions_loaded = 0;
    let profiler = EffectGpuProfiler::new(&gl, |_| {
        timing_functions_loaded += 1;
        None
    });
    assert_eq!(profiler.state_kind(), ProfilerStateKind::Disabled);
    assert_eq!(profiler.allocated_query_count_for_test(), 0);
    assert_eq!(timing_functions_loaded, 0);

    env.set(Some("1"), Some("true"));
    assert!(!ProfilerConfig::from_environment().stall_diagnostics_enabled);

    env.set(Some("1"), Some("1"));
    let both_enabled = ProfilerConfig::from_environment();
    assert!(both_enabled.gpu_timing_enabled);
    assert!(both_enabled.stall_diagnostics_enabled);
    assert_eq!(
        both_enabled.span_pool_capacity(),
        DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY
    );
    assert_eq!(
        query_object_capacity(both_enabled.span_pool_capacity()),
        Some(DIAGNOSTIC_TIMING_QUERY_OBJECT_CAPACITY)
    );
}

#[test]
fn nvx_extension_discovery_and_unsupported_sampling_issue_no_queries() {
    let mut extension_probes = 0;
    assert!(!discover_gpu_memory_info_support(false, || {
        extension_probes += 1;
        true
    }));
    assert_eq!(extension_probes, 0);

    let unsupported_extensions = HashSet::<String>::new();
    assert!(!discover_gpu_memory_info_support(true, || {
        unsupported_extensions.contains(GPU_MEMORY_INFO_EXTENSION)
    }));
    let supported_extensions = HashSet::from([GPU_MEMORY_INFO_EXTENSION.to_owned()]);
    assert!(discover_gpu_memory_info_support(true, || {
        supported_extensions.contains(GPU_MEMORY_INFO_EXTENSION)
    }));

    let mut tracker = GpuMemoryInfoTracker::default();
    let mut query_calls = 0;
    let sample = tracker.sample(false, |_| {
        query_calls += 1;
        123
    });
    assert_eq!(query_calls, 0);
    assert!(!sample.gpu_memory_info_available);
    assert!(!sample.gpu_memory_eviction_delta_known);
    assert_eq!(sample.gpu_memory_current_available_kib, 0);
}

#[test]
fn nvx_memory_samples_query_exact_tokens_and_report_monotonic_deltas() {
    let mut tracker = GpuMemoryInfoTracker::default();
    let mut queried = Vec::new();
    let first = tracker.sample(true, |pname| {
        queried.push(pname);
        match pname {
            GPU_MEMORY_INFO_CURRENT_AVAILABLE_VIDMEM_NVX => 8192,
            GPU_MEMORY_INFO_EVICTION_COUNT_NVX => 7,
            GPU_MEMORY_INFO_EVICTED_MEMORY_NVX => 128,
            _ => panic!("unexpected NVX token: {pname:#x}"),
        }
    });
    assert_eq!(
        queried,
        [
            GPU_MEMORY_INFO_CURRENT_AVAILABLE_VIDMEM_NVX,
            GPU_MEMORY_INFO_EVICTION_COUNT_NVX,
            GPU_MEMORY_INFO_EVICTED_MEMORY_NVX,
        ]
    );
    assert!(first.gpu_memory_info_available);
    assert_eq!(first.gpu_memory_current_available_kib, 8192);
    assert_eq!(first.gpu_memory_eviction_count, 7);
    assert_eq!(first.gpu_memory_evicted_kib, 128);
    assert!(!first.gpu_memory_eviction_delta_known);

    let second = tracker.sample(true, |pname| match pname {
        GPU_MEMORY_INFO_CURRENT_AVAILABLE_VIDMEM_NVX => 6144,
        GPU_MEMORY_INFO_EVICTION_COUNT_NVX => 9,
        GPU_MEMORY_INFO_EVICTED_MEMORY_NVX => 256,
        _ => panic!("unexpected NVX token: {pname:#x}"),
    });
    assert!(second.gpu_memory_eviction_delta_known);
    assert_eq!(second.gpu_memory_eviction_count_delta, 2);
    assert_eq!(second.gpu_memory_evicted_kib_delta, 128);

    let unchanged = tracker.sample(true, |pname| match pname {
        GPU_MEMORY_INFO_CURRENT_AVAILABLE_VIDMEM_NVX => 6144,
        GPU_MEMORY_INFO_EVICTION_COUNT_NVX => 9,
        GPU_MEMORY_INFO_EVICTED_MEMORY_NVX => 256,
        _ => panic!("unexpected NVX token: {pname:#x}"),
    });
    assert!(unchanged.gpu_memory_eviction_delta_known);
    assert_eq!(unchanged.gpu_memory_eviction_count_delta, 0);
    assert_eq!(unchanged.gpu_memory_evicted_kib_delta, 0);
}

#[test]
fn render_pass_kind_names_are_stable_machine_values() {
    for (kind, name) in [
        (RenderPassKind::SceneCapture, "scene"),
        (RenderPassKind::SurfaceCapture, "surface"),
        (RenderPassKind::NormalizeInput, "normalize"),
        (RenderPassKind::DualKawaseDownsample, "kawase_down"),
        (RenderPassKind::DualKawaseUpsample, "kawase_up"),
        (RenderPassKind::Fragment, "fragment"),
        (RenderPassKind::Blend, "blend"),
        (RenderPassKind::Mask, "mask"),
        (RenderPassKind::Composite, "composite"),
        (RenderPassKind::OutputPostProcess, "postprocess"),
    ] {
        assert_eq!(render_pass_kind_name(kind), name);
    }
}

#[test]
fn capture_max_effect_and_capture_attribution_identify_the_same_span() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let mut capture = pass_metadata(
        7,
        RenderPassKind::SurfaceCapture,
        700,
        Some(capture_metadata(
            CaptureTimingMode::FramebufferShaderCopy,
            2,
        )),
    );
    capture.instance_id = Some(77);
    capture.work.damage_rect_count = 4;
    capture.work.damage_bbox_pixels = 123_456;
    capture.work.target_width = 1_280;
    capture.work.target_height = 720;
    let capture_token = state.begin_pass(scope, capture).expect("capture slot");
    assert!(state.finish(capture_token));
    assert!(matches!(
        state.poll_front(true, Some((100, 600))),
        PollOutcome::Ready { record: None, .. }
    ));

    let effect_token = state
        .begin_pass(
            scope,
            pass_metadata(8, RenderPassKind::Composite, 900, None),
        )
        .expect("composite slot");
    assert!(state.finish(effect_token));
    assert!(matches!(
        state.poll_front(true, Some((100, 400))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((700, 1_000))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    let max_effect = record.max_effect_pass.expect("max effect pass");
    let max_capture = record.max_capture_pass.expect("max capture pass");
    assert_eq!(max_effect.pass_id, 7);
    assert_eq!(max_effect.instance_id, 77);
    assert_eq!(max_effect.kind, RenderPassKind::SurfaceCapture);
    assert_eq!(
        max_effect.capture_mode,
        Some(CaptureTimingMode::FramebufferShaderCopy)
    );
    assert_eq!(max_effect.damage_rect_count, 4);
    assert_eq!(max_effect.damage_bbox_pixels, 123_456);
    assert_eq!(max_effect.target_width, 1_280);
    assert_eq!(max_effect.target_height, 720);
    assert_eq!(max_capture.pass_id, max_effect.pass_id);
    assert_eq!(max_capture.instance_id, max_effect.instance_id);
    assert_eq!(max_capture.kind, max_effect.kind);
    assert_eq!(max_capture.mode, CaptureTimingMode::FramebufferShaderCopy);
    assert_eq!(max_capture.effect_pixels, 700);
    assert_eq!(max_capture.checkpoint_count, 2);
}

#[test]
fn max_capture_pass_carries_the_exact_slowest_replay_detail() {
    let mut state = TimingState::active_for_test(3);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let first = state
        .begin_pass(
            scope,
            pass_metadata(
                7,
                RenderPassKind::SceneCapture,
                70,
                Some(capture_metadata(CaptureTimingMode::Replay, 0)),
            ),
        )
        .expect("first capture slot");
    assert!(state.finish(first));
    state.attach_replay_execution_detail(first, Some(replay_detail(1)));
    assert!(matches!(
        state.poll_front(true, Some((100, 110))),
        PollOutcome::Ready { record: None, .. }
    ));

    let second_detail = replay_detail(20);
    let second = state
        .begin_pass(
            scope,
            pass_metadata(
                8,
                RenderPassKind::SurfaceCapture,
                80,
                Some(capture_metadata(CaptureTimingMode::Replay, 0)),
            ),
        )
        .expect("second capture slot");
    assert!(state.finish(second));
    state.attach_replay_execution_detail(second, Some(second_detail));
    assert!(matches!(
        state.poll_front(true, Some((100, 160))),
        PollOutcome::Ready { record: None, .. }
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

    assert_eq!(max.pass_id, 8);
    assert_eq!(max.replay_execution, Some(second_detail));
}

#[test]
fn framebuffer_max_capture_has_zero_replay_detail() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(
            scope,
            pass_metadata(
                7,
                RenderPassKind::SceneCapture,
                70,
                Some(capture_metadata(CaptureTimingMode::FramebufferBlit, 0)),
            ),
        )
        .expect("framebuffer capture slot");
    assert!(state.finish(pass));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    assert_eq!(
        record
            .max_capture_pass
            .expect("framebuffer max capture")
            .replay_execution,
        None
    );
}

#[test]
fn shader_copy_capture_timing_has_explicit_and_aggregate_fields() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(
            scope,
            pass_metadata(
                7,
                RenderPassKind::SceneCapture,
                70,
                Some(capture_metadata(
                    CaptureTimingMode::FramebufferShaderCopy,
                    1,
                )),
            ),
        )
        .expect("shader-copy capture slot");
    assert!(state.finish(pass));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };
    assert_eq!(record.framebuffer_capture_ns, 40);
    assert_eq!(record.framebuffer_shader_copy_capture_ns, 40);
    assert_eq!(record.framebuffer_capture_passes, 1);
    assert_eq!(record.framebuffer_shader_copy_capture_passes, 1);
    assert_eq!(record.framebuffer_capture_pixels, 70);
    assert_eq!(record.framebuffer_shader_copy_capture_pixels, 70);
}

#[test]
fn framebuffer_blit_capture_timing_has_path_specific_fields() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(
            scope,
            pass_metadata(
                7,
                RenderPassKind::SceneCapture,
                70,
                Some(capture_metadata(CaptureTimingMode::FramebufferBlit, 1)),
            ),
        )
        .expect("framebuffer-blit capture slot");
    assert!(state.finish(pass));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };
    assert_eq!(record.framebuffer_capture_ns, 40);
    assert_eq!(record.framebuffer_blit_capture_ns, 40);
    assert_eq!(record.framebuffer_capture_passes, 1);
    assert_eq!(record.framebuffer_blit_capture_passes, 1);
    assert_eq!(record.framebuffer_capture_pixels, 70);
    assert_eq!(record.framebuffer_blit_capture_pixels, 70);
    let line = format_gpu_timing_line(&record);
    assert!(line.contains("framebuffer_blit_capture_ns=40"));
    assert!(line.contains("framebuffer_blit_capture_passes=1"));
    assert!(line.contains("framebuffer_blit_capture_pixels=70"));
}

#[test]
fn invalid_or_dropped_replay_spans_have_no_max_detail() {
    let mut state = TimingState::active_for_test(1);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    assert!(
        state
            .begin_pass(
                scope,
                pass_metadata(
                    7,
                    RenderPassKind::SceneCapture,
                    70,
                    Some(capture_metadata(CaptureTimingMode::Replay, 0)),
                ),
            )
            .is_none()
    );
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };
    assert!(record.max_capture_pass.is_none());
}

#[test]
fn invalid_capture_span_does_not_contribute_to_attribution() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(
            scope,
            pass_metadata(
                7,
                RenderPassKind::SceneCapture,
                700,
                Some(capture_metadata(CaptureTimingMode::FramebufferBlit, 2)),
            ),
        )
        .expect("capture slot");
    assert!(state.finish(pass));
    state.attach_replay_execution_detail(pass, Some(replay_detail(4)));
    assert_eq!(
        state.poll_front(true, Some((200, 100))),
        PollOutcome::Invalid
    );
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    assert_eq!(record.capture_ns(), 0);
    assert_eq!(record.framebuffer_capture_passes, 0);
    assert_eq!(record.checkpoint_capture_ns, 0);
    assert!(record.max_capture_pass.is_none());
    assert!(record.max_effect_pass.is_none());
    assert_eq!(record.dropped_passes, 1);
}

#[test]
fn execution_summaries_follow_scope_id_not_frame_id() {
    let mut state = TimingState::active_for_test(4);
    let first = state.begin_scope(Some(120)).expect("first scope");
    let second = state.begin_scope(Some(120)).expect("second scope");
    let admission = CheckpointCacheAdmissionStats {
        candidates_total: 9,
        candidates_considered: 9,
        resident_candidates: 7,
        skipped_budget: 2,
        skipped_hard_budget: 1,
        skipped_checkpoint_budget: 1,
        skipped_budget_bytes: 6_291_456,
        skipped_hard_budget_bytes: 3_145_728,
        skipped_checkpoint_budget_bytes: 3_145_728,
        graph_peak_known: true,
        graph_peak_bytes: 12_000_000,
        base_checked_out_bytes: 31_285_016,
        hard_budget_bytes: 128 * 1024 * 1024,
        checkpoint_cache_soft_budget_bytes: 64 * 1024 * 1024,
        checkpoint_cache_bytes_at_admission: 60_000_000,
        budget_bytes: 128 * 1024 * 1024,
        additional_budget_needed_for_all_candidates_bytes: 6_291_456,
        additional_budget_needed_known: true,
        additional_checkpoint_budget_needed_for_all_candidates_bytes: 5_000_000,
        additional_checkpoint_budget_needed_known: true,
        ..Default::default()
    };
    assert!(state.finish(first.total));
    assert!(state.finish(second.total));
    assert!(state.attach_capture_execution_summary(
        first,
        CaptureExecutionTimingSummary {
            capture_execution_pixels: 111,
            replay_capture_command_region_pairs: 11,
            replay_capture_host_cpu_ns: 101,
            replay_capture_cache_hits: 2,
            replay_capture_cache_full_refreshes: 1,
            replay_capture_cache_zero_copy_hits: 1,
            replay_capture_cache_update_pixels: 256,
            replay_capture_cache_domain_pixels: 512,
            replay_capture_cache_saved_pixels: 256,
            checkpoint_cache_admission: admission,
            ..Default::default()
        },
    ));
    assert!(state.attach_capture_execution_summary(
        second,
        CaptureExecutionTimingSummary {
            capture_execution_pixels: 222,
            replay_capture_command_region_pairs: 22,
            replay_capture_host_cpu_ns: 202,
            ..Default::default()
        },
    ));

    let first_record = match state.poll_front(true, Some((100, 140))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected first outcome: {outcome:?}"),
    };
    let second_record = match state.poll_front(true, Some((200, 240))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected second outcome: {outcome:?}"),
    };

    assert_eq!(first_record.capture_execution_pixels, 111);
    assert_eq!(second_record.capture_execution_pixels, 222);
    assert_eq!(first_record.replay_capture_command_region_pairs, 11);
    assert_eq!(second_record.replay_capture_command_region_pairs, 22);
    assert_eq!(first_record.replay_capture_host_cpu_ns, 101);
    assert_eq!(second_record.replay_capture_host_cpu_ns, 202);
    assert_eq!(first_record.replay_capture_cache_hits, 2);
    assert_eq!(first_record.replay_capture_cache_full_refreshes, 1);
    assert_eq!(first_record.replay_capture_cache_zero_copy_hits, 1);
    assert_eq!(first_record.replay_capture_cache_update_pixels, 256);
    assert_eq!(first_record.replay_capture_cache_domain_pixels, 512);
    assert_eq!(first_record.replay_capture_cache_saved_pixels, 256);
    assert_eq!(first_record.checkpoint_cache_admission, admission);
    assert_eq!(
        second_record.checkpoint_cache_admission,
        CheckpointCacheAdmissionStats::default()
    );
    let line = format_gpu_timing_line(&first_record);
    for field in [
        "checkpoint_cache_candidates=9",
        "checkpoint_cache_candidates_considered=9",
        "checkpoint_cache_resident_candidates=7",
        "checkpoint_cache_new_admissions=0",
        "checkpoint_cache_skipped_entry_limit=0",
        "checkpoint_cache_skipped_graph_peak_unknown=0",
        "checkpoint_cache_skipped_graph_pressure=0",
        "checkpoint_cache_skipped_budget=2",
        "checkpoint_cache_skipped_hard_budget=1",
        "checkpoint_cache_skipped_hard_budget_bytes=3145728",
        "checkpoint_cache_skipped_soft_budget=1",
        "checkpoint_cache_skipped_soft_budget_bytes=3145728",
        "checkpoint_cache_skipped_size=0",
        "checkpoint_cache_skipped_allocation=0",
        "checkpoint_cache_skipped_budget_bytes=6291456",
        "checkpoint_cache_graph_peak_known=1",
        "checkpoint_cache_graph_peak_bytes=12000000",
        "checkpoint_cache_base_checked_out_bytes=31285016",
        "checkpoint_cache_budget_bytes=134217728",
        "checkpoint_cache_additional_budget_needed_bytes=6291456",
        "checkpoint_cache_additional_budget_needed_known=1",
        "checkpoint_cache_cleared_for_graph_pressure=0",
        "effect_resource_hard_budget_bytes=134217728",
        "checkpoint_cache_soft_budget_bytes=67108864",
        "checkpoint_cache_bytes_at_admission=60000000",
        "checkpoint_cache_additional_checkpoint_budget_needed_for_all_candidates_bytes=5000000",
        "checkpoint_cache_additional_checkpoint_budget_needed_known=1",
        "replay_capture_cache_hits=2",
        "replay_capture_cache_full_refreshes=1",
        "replay_capture_cache_zero_copy_hits=1",
        "replay_capture_cache_update_pixels=256",
        "replay_capture_cache_domain_pixels=512",
        "replay_capture_cache_saved_pixels=256",
    ] {
        assert!(line.contains(field), "missing {field} in {line}");
    }
}

#[test]
fn max_effect_attribution_follows_scope_id_when_frame_ids_match() {
    let mut state = TimingState::active_for_test(4);
    let first = state.begin_scope(Some(120)).expect("first scope");
    let second = state.begin_scope(Some(120)).expect("second scope");

    let mut first_metadata = pass_metadata(11, RenderPassKind::Fragment, 111, None);
    first_metadata.instance_id = Some(101);
    first_metadata.work.damage_rect_count = 1;
    first_metadata.work.damage_bbox_pixels = 111;
    first_metadata.work.target_width = 320;
    first_metadata.work.target_height = 240;
    let first_pass = state.begin_pass(first, first_metadata).expect("first pass");
    assert!(state.finish(first_pass));
    assert!(matches!(
        state.poll_front(true, Some((100, 201))),
        PollOutcome::Ready { record: None, .. }
    ));

    let mut second_metadata = pass_metadata(22, RenderPassKind::Mask, 222, None);
    second_metadata.instance_id = Some(202);
    second_metadata.work.damage_rect_count = 2;
    second_metadata.work.damage_bbox_pixels = 222;
    second_metadata.work.target_width = 640;
    second_metadata.work.target_height = 480;
    let second_pass = state
        .begin_pass(second, second_metadata)
        .expect("second pass");
    assert!(state.finish(second_pass));
    assert!(matches!(
        state.poll_front(true, Some((100, 302))),
        PollOutcome::Ready { record: None, .. }
    ));

    assert!(state.finish(first.total));
    assert!(state.finish(second.total));
    let first_record = match state.poll_front(true, Some((500, 900))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected first scope outcome: {outcome:?}"),
    };
    let second_record = match state.poll_front(true, Some((600, 1_000))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected second scope outcome: {outcome:?}"),
    };

    assert_eq!(first_record.frame_id, second_record.frame_id);
    let first_max = first_record.max_effect_pass.expect("first max effect");
    let second_max = second_record.max_effect_pass.expect("second max effect");
    assert_eq!(first_max.pass_id, 11);
    assert_eq!(first_max.instance_id, 101);
    assert_eq!(first_max.damage_rect_count, 1);
    assert_eq!(first_max.target_width, 320);
    assert_eq!(first_max.target_height, 240);
    assert_eq!(second_max.pass_id, 22);
    assert_eq!(second_max.instance_id, 202);
    assert_eq!(second_max.damage_rect_count, 2);
    assert_eq!(second_max.target_width, 640);
    assert_eq!(second_max.target_height, 480);
}

#[test]
fn stale_total_scope_cannot_attach_to_a_reused_slot() {
    let mut state = TimingState::active_for_test(1);
    let stale = state.begin_scope(Some(120)).expect("stale scope");
    assert!(!state.attach_capture_execution_summary(
        stale,
        CaptureExecutionTimingSummary {
            capture_execution_pixels: 999,
            ..Default::default()
        },
    ));
    assert!(state.finish(stale.total));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready {
            record: Some(_),
            ..
        }
    ));

    let current = state.begin_scope(Some(120)).expect("current scope");
    assert!(!state.finish(stale.total));
    assert!(state.finish(current.total));
    assert!(!state.attach_capture_execution_summary(
        stale,
        CaptureExecutionTimingSummary {
            capture_execution_pixels: 777,
            ..Default::default()
        },
    ));
    assert!(state.attach_capture_execution_summary(
        current,
        CaptureExecutionTimingSummary {
            capture_execution_pixels: 222,
            ..Default::default()
        },
    ));

    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };
    assert_eq!(record.capture_execution_pixels, 222);
}

#[test]
fn replay_max_without_detail_preserves_missing_evidence() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(
            scope,
            pass_metadata(
                7,
                RenderPassKind::SceneCapture,
                70,
                Some(capture_metadata(CaptureTimingMode::Replay, 0)),
            ),
        )
        .expect("replay capture slot");
    assert!(state.finish(pass));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    let max = record.max_capture_pass.expect("replay max capture");
    assert_eq!(max.replay_execution, None);
    assert!(!max_capture_replay_detail_available(&record));
}

#[test]
fn replay_max_with_detail_sets_availability_field() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(
            scope,
            pass_metadata(
                7,
                RenderPassKind::SceneCapture,
                70,
                Some(capture_metadata(CaptureTimingMode::Replay, 0)),
            ),
        )
        .expect("replay capture slot");
    assert!(state.finish(pass));
    state.attach_replay_execution_detail(pass, Some(replay_detail(9)));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(state.finish(scope.total));
    let record = match state.poll_front(true, Some((200, 300))) {
        PollOutcome::Ready {
            record: Some(record),
            ..
        } => record,
        outcome => panic!("unexpected outcome: {outcome:?}"),
    };

    assert!(max_capture_replay_detail_available(&record));
    assert!(format_gpu_timing_line(&record).contains("max_capture_replay_detail_available=1"));
}

#[test]
fn replay_host_timing_fields_remain_zero_when_the_profiler_gate_is_disabled() {
    let detail = ReplayCaptureExecutionDetail::default();

    assert_eq!(detail.host_cpu_ns, 0);
    assert_eq!(detail.selection_cpu_ns, 0);
    assert_eq!(detail.visibility_cpu_ns, 0);
    assert_eq!(detail.draw_submit_cpu_ns, 0);
}

#[test]
fn attribution_does_not_change_query_pool_capacity() {
    assert_eq!(TIMING_QUERY_OBJECT_CAPACITY, TIMING_SPAN_POOL_CAPACITY * 2);
    let profiler = EffectGpuProfiler::active_for_test(TIMING_SPAN_POOL_CAPACITY);
    assert_eq!(
        profiler.allocated_query_count_for_test(),
        TIMING_QUERY_OBJECT_CAPACITY
    );
}

#[test]
fn total_completion_returns_one_graph_record() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    assert!(state.finish(pass));
    assert!(matches!(
        state.poll_front(true, Some((100, 140))),
        PollOutcome::Ready { record: None, .. }
    ));
    assert!(state.finish(scope.total));
    assert!(matches!(
        state.poll_front(true, Some((200, 260))),
        PollOutcome::Ready {
            record: Some(_),
            ..
        }
    ));
}

#[test]
fn timing_scope_roles_separate_shared_build_from_effect_graph() {
    let mut state = TimingState::active_for_test(4);
    let _graph = state.begin_scope(Some(120)).expect("effect graph scope");
    let _shared = state
        .begin_scope_with_role(Some(120), TimingScopeRole::PrecomputedBuild)
        .expect("precomputed build scope");
    assert_eq!(state.aggregates[0].scope_role, TimingScopeRole::EffectGraph);
    assert_eq!(
        state.aggregates[1].scope_role,
        TimingScopeRole::PrecomputedBuild
    );
    assert_eq!(
        TimingScopeRole::PrecomputedBuild.as_str(),
        "precomputed_build"
    );
    assert_eq!(TimingScopeRole::EffectGraph.as_str(), "effect_graph");
}

#[test]
fn shared_build_capture_and_kawase_stages_share_one_timed_scope() {
    let mut state = TimingState::active_for_test(8);
    let scope = state
        .begin_scope_with_role(Some(120), TimingScopeRole::PrecomputedBuild)
        .expect("shared build scope");
    let stages = [
        (
            RenderPassKind::SceneCapture,
            1_000,
            Some(CaptureTimingMode::Replay),
        ),
        (RenderPassKind::DualKawaseDownsample, 250, None),
        (RenderPassKind::DualKawaseDownsample, 64, None),
        (RenderPassKind::DualKawaseUpsample, 250, None),
        (RenderPassKind::DualKawaseUpsample, 1_000, None),
    ];
    for (index, (kind, pixels, capture_mode)) in stages.into_iter().enumerate() {
        let capture = capture_mode.map(|mode| capture_metadata(mode, 0));
        let mut metadata = pass_metadata(index as u64 + 1, kind, pixels, capture);
        metadata.instance_id = Some(FRAME_SHARED_TIMING_INSTANCE_ID);
        resolve_test_pass(
            &mut state,
            scope,
            metadata,
            110 + index as u64 * 20,
            130 + index as u64 * 20,
        );
    }
    let record = resolve_test_total(&mut state, scope, 100, 300);

    assert_eq!(record.frame_id, Some(120));
    assert_eq!(record.scope_role, TimingScopeRole::PrecomputedBuild);
    assert_eq!(record.timed_passes, 5);
    assert_eq!(record.scene_capture_passes, 1);
    assert_eq!(record.scene_capture_ns, 20);
    assert_eq!(record.replay_capture_passes, 1);
    assert_eq!(
        record.durations_ns[TimingCategory::DualKawaseDownsample.index()],
        40
    );
    assert_eq!(
        record.durations_ns[TimingCategory::DualKawaseUpsample.index()],
        40
    );
    assert_eq!(record.max_capture_pass.unwrap().instance_id, 0);
    assert_eq!(record.max_effect_pass.unwrap().instance_id, 0);
}

#[test]
fn frame_shared_timing_instance_id_cannot_collide_with_effect_ids() {
    assert!(EffectInstanceId::new(FRAME_SHARED_TIMING_INSTANCE_ID).is_none());
    assert!(EffectInstanceId::new(FRAME_SHARED_TIMING_INSTANCE_ID + 1).is_some());
}

#[test]
fn disjoint_invalidates_all_pending_measurements() {
    let mut state = TimingState::active_for_test(4);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    assert!(state.set_stall_diagnostics_enabled(scope, true));
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    let checkpoint = state
        .begin_checkpoint_scene_replay(
            scope,
            8,
            80,
            RenderPassKind::SceneCapture,
            1,
            checkpoint_scene_replay_work(1),
        )
        .expect("checkpoint replay slot");
    assert!(state.finish(pass));
    assert!(state.reserve_checkpoint_replay_command_budget(scope, 1));
    let mut context = command_timing_context(scope, SceneReplayTimingSpan { token: checkpoint }, 1);
    let command = state
        .begin_checkpoint_replay_command(
            &mut context,
            checkpoint_command_metadata(3, ReplayCommandLayerIdentity::Solid),
        )
        .expect("command slot");
    assert!(state.finish(command));
    assert!(state.attach_checkpoint_replay_command_execution_detail(
        command,
        1,
        CheckpointReplayCommandHostTiming::default(),
    ));
    assert!(state.finish(checkpoint));
    assert!(state.attach_checkpoint_scene_replay_execution_detail(
        checkpoint,
        Some(checkpoint_scene_replay_detail(1))
    ));
    assert!(state.finish(scope.total));
    assert_eq!(state.invalidate_pending_for_test(), 4);
    assert_eq!(state.disjoint_invalidated_span_count(), 4);
    assert_eq!(state.pending_span_count(), 0);
    assert_eq!(state.free_slot_count(), 4);
}
