use super::*;

#[test]
fn formatting_is_stable_unique_and_distinguishes_checkpoint_passes() {
    let record = GpuTimingRecord {
        cost_report: None,
        frame_id: Some(120),
        scope_id: 31,
        scope_role: TimingScopeRole::EffectGraph,
        total_ns: 281_400,
        durations_ns: [41_200, 0, 0, 78_300, 109_700, 0, 0, 0, 52_200, 0],
        pixels: [640, 0, 0, 320, 160, 0, 0, 0, 640, 0],
        timed_passes: 6,
        dropped_passes: 0,
        query_pool_capacity: TIMING_QUERY_OBJECT_CAPACITY,
        query_pool_high_water: 14,
        dropped_spans: 0,
        disjoint_invalidated_spans: 0,
        scene_capture_ns: 0,
        surface_capture_ns: 0,
        replay_capture_ns: 0,
        framebuffer_capture_ns: 0,
        framebuffer_blit_capture_ns: 0,
        framebuffer_shader_copy_capture_ns: 0,
        checkpoint_capture_ns: 0,
        scene_capture_passes: 0,
        surface_capture_passes: 0,
        replay_capture_passes: 0,
        framebuffer_capture_passes: 0,
        framebuffer_blit_capture_passes: 0,
        framebuffer_shader_copy_capture_passes: 0,
        checkpoint_capture_passes: 3,
        scene_capture_pixels: 0,
        surface_capture_pixels: 0,
        replay_capture_pixels: 0,
        framebuffer_capture_pixels: 0,
        framebuffer_blit_capture_pixels: 0,
        framebuffer_shader_copy_capture_pixels: 0,
        checkpoint_capture_pixels: 0,
        capture_execution_pixels: 0,
        scene_capture_execution_pixels: 0,
        surface_capture_execution_pixels: 0,
        replay_capture_execution_pixels: 0,
        framebuffer_capture_execution_pixels: 0,
        framebuffer_shader_copy_capture_execution_pixels: 0,
        checkpoint_capture_execution_pixels: 0,
        replay_capture_execution_passes: 0,
        framebuffer_capture_execution_passes: 0,
        checkpoint_capture_execution_passes: 2,
        replay_capture_commands: 0,
        checkpoint_dependency_edges: 0,
        replay_capture_materialization_rects: 0,
        replay_capture_execution_regions: 0,
        replay_capture_disjoint_overflows: 0,
        replay_capture_command_region_pairs: 0,
        replay_capture_scene_scan_pairs: 0,
        replay_capture_planner_commands_visited: 0,
        replay_capture_planner_commands_drawable: 0,
        replay_capture_commands_executed: 0,
        replay_capture_draw_calls: 0,
        replay_capture_host_cpu_ns: 0,
        replay_capture_selection_cpu_ns: 0,
        replay_capture_visibility_cpu_ns: 0,
        replay_capture_draw_submit_cpu_ns: 0,
        composite_scene_replay_timing_available: true,
        composite_scene_replay_expected_spans: 0,
        composite_scene_replay_resolved_spans: 0,
        composite_scene_replay_gpu_ns: 0,
        composite_scene_replay_host_cpu_ns: 0,
        composite_scene_replay_scene_scan_pairs: 0,
        composite_scene_replay_commands_executed: 0,
        composite_scene_replay_draw_calls: 0,
        composite_scene_replay_texture_binds: 0,
        checkpoint_scene_replay_timing_available: true,
        checkpoint_scene_replay_expected_spans: 0,
        checkpoint_scene_replay_resolved_spans: 0,
        checkpoint_scene_replay_gpu_ns: 0,
        checkpoint_scene_replay_host_cpu_ns: 0,
        checkpoint_scene_replay_scene_scan_pairs: 0,
        checkpoint_scene_replay_commands_executed: 0,
        checkpoint_scene_replay_draw_calls: 0,
        checkpoint_scene_replay_texture_binds: 0,
        checkpoint_replay_command_timing_enabled: false,
        checkpoint_replay_command_timing_available: false,
        checkpoint_replay_command_budget_limit: MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE,
        checkpoint_replay_command_budget_reserved: 0,
        checkpoint_replay_command_budget_exhausted: false,
        checkpoint_replay_command_expected_spans: 0,
        checkpoint_replay_command_resolved_spans: 0,
        checkpoint_replay_command_gpu_ns: 0,
        checkpoint_replay_command_host_cpu_ns: 0,
        checkpoint_replay_command_residual_available: false,
        checkpoint_replay_command_residual_ns: 0,
        max_checkpoint_replay_command: None,
        graph_residual_attribution_available: false,
        scene_replay_attributed_ns: 0,
        graph_residual_unattributed_ns: 0,
        capture_execution_summary_available: false,
        checkpoint_cache_hits: 0,
        checkpoint_cache_full_refreshes: 0,
        checkpoint_cache_zero_copy_hits: 0,
        checkpoint_cache_update_pixels: 0,
        checkpoint_cache_domain_pixels: 0,
        checkpoint_cache_saved_pixels: 0,
        replay_capture_cache_hits: 0,
        replay_capture_cache_full_refreshes: 0,
        replay_capture_cache_zero_copy_hits: 0,
        replay_capture_cache_update_pixels: 0,
        replay_capture_cache_domain_pixels: 0,
        replay_capture_cache_saved_pixels: 0,
        checkpoint_causal_proven_unchanged: 0,
        checkpoint_causal_unproven: 0,
        checkpoint_causal_dependency_changed: 0,
        checkpoint_causal_scene_prefix_changed: 0,
        checkpoint_cache_entries: 0,
        checkpoint_cache_bytes: 0,
        checkpoint_cache_admission: CheckpointCacheAdmissionStats::default(),
        capture_downsample_fusion_candidates: 3,
        capture_downsample_fusion_executed: 2,
        capture_downsample_fusion_elided_capture_pixels: 345,
        capture_downsample_fusion_output_pixels: 78,
        capture_downsample_fusion_ineligible: 1,
        max_capture_pass: None,
        max_effect_pass: None,
        max_composite_scene_replay: None,
        max_checkpoint_scene_replay: None,
        diagnostics: GpuTimingDiagnosticsRecord::default(),
        graph_gap_attribution_available: false,
        max_graph_gap: GraphGapTiming::unavailable(),
    };
    let line = format_gpu_timing_line(&record);
    assert!(line.contains("scope_role=effect_graph"));
    let shared_line = format_gpu_timing_line(&GpuTimingRecord {
        scope_role: TimingScopeRole::PrecomputedBuild,
        ..record
    });
    assert!(shared_line.contains("scope_role=precomputed_build"));
    let mut keys = HashSet::new();
    for field in line.split_whitespace() {
        let (key, _) = field.split_once('=').expect("telemetry key=value field");
        assert!(keys.insert(key), "duplicate telemetry key: {key}");
    }
    for key in [
        "pass_timed_ns",
        "graph_unattributed_ns",
        "max_effect_pass_ns",
        "max_effect_pass_id",
        "max_effect_instance_id",
        "max_effect_kind",
        "max_effect_capture_mode",
        "max_effect_pixels",
        "max_effect_damage_rects",
        "max_effect_damage_bbox_pixels",
        "max_effect_target_width",
        "max_effect_target_height",
        "effect_graph_host_cpu_ns",
        "effect_pass_host_cpu_ns",
        "max_effect_pass_host_cpu_ns",
        "max_effect_pass_execute_host_cpu_ns",
        "max_effect_pass_begin_query_host_cpu_ns",
        "max_effect_pass_end_query_host_cpu_ns",
        "max_host_effect_pass_cpu_ns",
        "max_host_effect_pass_id",
        "max_host_effect_instance_id",
        "max_host_effect_kind",
        "max_host_effect_pass_kind",
        "max_host_effect_pass_gpu_ns",
        "max_host_effect_pass_execute_cpu_ns",
        "max_host_effect_pass_begin_query_cpu_ns",
        "max_host_effect_pass_end_query_cpu_ns",
        "gpu_stall_diagnostics_enabled",
        "gpu_memory_info_available",
        "gpu_memory_current_available_kib",
        "gpu_memory_eviction_count",
        "gpu_memory_evicted_kib",
        "gpu_memory_eviction_delta_known",
        "gpu_memory_eviction_count_delta",
        "gpu_memory_evicted_kib_delta",
        "gpu_memory_sample_host_cpu_ns",
        "graph_gap_attribution_available",
        "max_graph_gap_ns",
        "max_graph_gap_position",
        "max_graph_gap_after_pass_id",
        "max_graph_gap_after_instance_id",
        "max_graph_gap_after_kind",
        "max_graph_gap_after_capture_mode",
        "max_graph_gap_after_checkpoint_count",
        "max_graph_gap_before_pass_id",
        "max_graph_gap_before_instance_id",
        "max_graph_gap_before_kind",
        "max_graph_gap_before_capture_mode",
        "max_graph_gap_before_checkpoint_count",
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
        "checkpoint_replay_command_timing_enabled",
        "checkpoint_replay_command_timing_available",
        "checkpoint_replay_command_budget_limit",
        "checkpoint_replay_command_budget_reserved",
        "checkpoint_replay_command_budget_exhausted",
        "checkpoint_replay_command_expected_spans",
        "checkpoint_replay_command_resolved_spans",
        "checkpoint_replay_command_gpu_ns",
        "checkpoint_replay_command_host_cpu_ns",
        "checkpoint_replay_command_residual_available",
        "checkpoint_replay_command_residual_ns",
        "max_checkpoint_replay_command_gpu_ns",
        "max_checkpoint_replay_command_host_cpu_ns",
        "max_checkpoint_replay_command_owner_pass_id",
        "max_checkpoint_replay_command_owner_instance_id",
        "max_checkpoint_replay_command_owner_kind",
        "max_checkpoint_replay_command_checkpoint_count",
        "max_checkpoint_replay_command_index",
        "max_checkpoint_replay_command_layer",
        "max_checkpoint_replay_command_layer_id",
        "max_checkpoint_replay_command_sampling",
        "max_checkpoint_replay_command_planned_clips",
        "max_checkpoint_replay_command_draw_calls",
        "max_checkpoint_replay_command_vertex_count",
        "max_checkpoint_replay_command_surface_id",
        "max_checkpoint_replay_command_surface_generation",
        "max_checkpoint_replay_command_commit_sequence",
        "max_checkpoint_replay_command_buffer_id",
        "max_checkpoint_replay_command_buffer_source",
        "max_checkpoint_replay_command_buffer_width",
        "max_checkpoint_replay_command_buffer_height",
        "max_checkpoint_replay_command_render_backend",
        "max_checkpoint_replay_command_dmabuf_fourcc",
        "max_checkpoint_replay_command_dmabuf_plane_count",
        "max_checkpoint_replay_command_dmabuf_plane0_modifier",
        "max_checkpoint_replay_command_resource_present",
        "max_checkpoint_replay_command_resource_egl_image_backed",
        "max_checkpoint_replay_command_resource_generation",
        "max_checkpoint_replay_command_resource_dmabuf_backed",
        "max_checkpoint_replay_command_resource_dmabuf_buffer_id",
        "max_checkpoint_replay_command_resource_shm_synced_commit",
        "max_checkpoint_replay_command_surface_resource_buffer_match",
        "max_checkpoint_replay_command_execute_host_cpu_ns",
        "max_checkpoint_replay_command_begin_query_host_cpu_ns",
        "max_checkpoint_replay_command_end_query_host_cpu_ns",
        "checkpoint_cache_candidates",
        "checkpoint_cache_candidates_considered",
        "checkpoint_cache_resident_candidates",
        "checkpoint_cache_new_admissions",
        "checkpoint_cache_skipped_entry_limit",
        "checkpoint_cache_skipped_graph_peak_unknown",
        "checkpoint_cache_skipped_graph_pressure",
        "checkpoint_cache_skipped_budget",
        "checkpoint_cache_skipped_hard_budget",
        "checkpoint_cache_skipped_hard_budget_bytes",
        "checkpoint_cache_skipped_soft_budget",
        "checkpoint_cache_skipped_soft_budget_bytes",
        "checkpoint_cache_skipped_size",
        "checkpoint_cache_skipped_allocation",
        "checkpoint_cache_skipped_budget_bytes",
        "checkpoint_cache_graph_peak_known",
        "checkpoint_cache_graph_peak_bytes",
        "checkpoint_cache_base_checked_out_bytes",
        "checkpoint_cache_budget_bytes",
        "checkpoint_cache_additional_budget_needed_bytes",
        "checkpoint_cache_additional_budget_needed_known",
        "checkpoint_cache_cleared_for_graph_pressure",
        "effect_resource_hard_budget_bytes",
        "checkpoint_cache_soft_budget_bytes",
        "checkpoint_cache_bytes_at_admission",
        "checkpoint_cache_additional_checkpoint_budget_needed_for_all_candidates_bytes",
        "checkpoint_cache_additional_checkpoint_budget_needed_known",
        "capture_downsample_fusion_candidates",
        "capture_downsample_fusion_executed",
        "capture_downsample_fusion_elided_capture_pixels",
        "capture_downsample_fusion_output_pixels",
        "capture_downsample_fusion_ineligible",
    ] {
        assert_eq!(
            line.split_whitespace()
                .filter_map(|field| field.split_once('='))
                .filter(|(field_key, _)| *field_key == key)
                .count(),
            1,
            "{key}"
        );
    }
    assert!(line.contains("pass_timed_ns=281400"));
    assert!(line.contains("graph_unattributed_ns=0"));
    assert!(line.contains("max_effect_pass_ns=0"));
    assert!(line.contains("effect_graph_host_cpu_ns=0"));
    assert!(line.contains("effect_pass_host_cpu_ns=0"));
    assert!(line.contains("gpu_stall_diagnostics_enabled=0"));
    assert!(line.contains("gpu_memory_info_available=0"));
    assert!(line.contains("gpu_memory_eviction_delta_known=0"));
    assert!(line.contains("max_host_effect_pass_kind=none"));
    assert!(line.contains("max_effect_pass_id=0"));
    assert!(line.contains("max_effect_instance_id=0"));
    assert!(line.contains("max_effect_kind=none"));
    assert!(line.contains("max_effect_capture_mode=none"));
    assert!(line.contains("max_effect_pixels=0"));
    assert!(line.contains("max_effect_damage_rects=0"));
    assert!(line.contains("max_effect_damage_bbox_pixels=0"));
    assert!(line.contains("max_effect_target_width=0"));
    assert!(line.contains("max_effect_target_height=0"));
    assert!(line.contains("max_checkpoint_replay_command_surface_id=0"));
    assert!(line.contains("max_checkpoint_replay_command_buffer_source=none"));
    assert!(line.contains("max_checkpoint_replay_command_buffer_id=0"));
    assert!(line.contains("max_checkpoint_replay_command_dmabuf_fourcc=none"));
    assert!(line.contains("max_checkpoint_replay_command_dmabuf_plane0_modifier=none"));
    assert!(line.contains("max_checkpoint_replay_command_resource_shm_synced_commit=none"));
    assert!(line.contains("graph_gap_attribution_available=0"));
    assert!(line.contains("max_graph_gap_ns=0"));
    assert!(line.contains("max_graph_gap_position=none"));
    assert!(line.contains("max_graph_gap_after_pass_id=0"));
    assert!(line.contains("max_graph_gap_after_instance_id=0"));
    assert!(line.contains("max_graph_gap_after_kind=none"));
    assert!(line.contains("max_graph_gap_after_capture_mode=none"));
    assert!(line.contains("max_graph_gap_after_checkpoint_count=0"));
    assert!(line.contains("max_graph_gap_before_pass_id=0"));
    assert!(line.contains("max_graph_gap_before_instance_id=0"));
    assert!(line.contains("max_graph_gap_before_kind=none"));
    assert!(line.contains("max_graph_gap_before_capture_mode=none"));
    assert!(line.contains("max_graph_gap_before_checkpoint_count=0"));
    assert!(line.contains("composite_scene_replay_timing_available=1"));
    assert!(line.contains("scope_role=effect_graph"));
    assert!(line.contains("composite_scene_replay_expected_spans=0"));
    assert!(line.contains("composite_scene_replay_resolved_spans=0"));
    assert!(line.contains("composite_scene_replay_gpu_ns=0"));
    assert!(line.contains("max_composite_scene_replay_gpu_ns=0"));
    let mut category_sum_exceeds_total = record;
    category_sum_exceeds_total.total_ns = 100;
    let saturated_line = format_gpu_timing_line(&category_sum_exceeds_total);
    assert!(saturated_line.contains("graph_unattributed_ns=0"));
    assert!(line.contains("checkpoint_capture_passes=3"));
    assert!(line.contains("checkpoint_capture_execution_passes=2"));
    assert!(line.contains("capture_downsample_fusion_candidates=3"));
    assert!(line.contains("capture_downsample_fusion_executed=2"));
    assert!(line.contains("capture_downsample_fusion_elided_capture_pixels=345"));
    assert!(line.contains("capture_downsample_fusion_output_pixels=78"));
    assert!(line.contains("capture_downsample_fusion_ineligible=1"));
    let legacy_line = line.replace(
            " capture_downsample_fusion_candidates=3 capture_downsample_fusion_executed=2 capture_downsample_fusion_elided_capture_pixels=345 capture_downsample_fusion_output_pixels=78 capture_downsample_fusion_ineligible=1",
            "",
        );
    let legacy_line = legacy_line.replace(" scope_role=effect_graph", "");
    let (legacy_prefix, diagnostics_and_suffix) = legacy_line
        .split_once(" effect_graph_host_cpu_ns=")
        .expect("diagnostics fields follow legacy timing fields");
    let (_, legacy_suffix) = diagnostics_and_suffix
        .split_once(" max_capture_replay_detail_available=")
        .expect("legacy appended fields follow diagnostics fields");
    let legacy_line =
        format!("{legacy_prefix} max_capture_replay_detail_available={legacy_suffix}");
    assert_eq!(
            legacy_line
                .split(" checkpoint_cache_candidates=")
                .next()
                .expect("admission fields follow legacy timing fields")
                .strip_suffix(" max_capture_replay_detail_available=0 pass_timed_ns=281400 graph_unattributed_ns=0 max_effect_pass_ns=0 max_effect_pass_id=0 max_effect_instance_id=0 max_effect_kind=none max_effect_capture_mode=none max_effect_pixels=0 max_effect_damage_rects=0 max_effect_damage_bbox_pixels=0 max_effect_target_width=0 max_effect_target_height=0 graph_gap_attribution_available=0 max_graph_gap_ns=0 max_graph_gap_position=none max_graph_gap_after_pass_id=0 max_graph_gap_after_instance_id=0 max_graph_gap_after_kind=none max_graph_gap_after_capture_mode=none max_graph_gap_after_checkpoint_count=0 max_graph_gap_before_pass_id=0 max_graph_gap_before_instance_id=0 max_graph_gap_before_kind=none max_graph_gap_before_capture_mode=none max_graph_gap_before_checkpoint_count=0 composite_scene_replay_timing_available=1 composite_scene_replay_expected_spans=0 composite_scene_replay_resolved_spans=0 composite_scene_replay_gpu_ns=0 composite_scene_replay_host_cpu_ns=0 composite_scene_replay_scene_scan_pairs=0 composite_scene_replay_commands_executed=0 composite_scene_replay_draw_calls=0 composite_scene_replay_texture_binds=0 max_composite_scene_replay_gpu_ns=0 max_composite_scene_replay_pass_id=0 max_composite_scene_replay_instance_id=0 max_composite_scene_replay_command_start=0 max_composite_scene_replay_command_end=0 max_composite_scene_replay_command_count=0 max_composite_scene_replay_scene_commands=0 max_composite_scene_replay_active_work_rects=0 max_composite_scene_replay_active_work_pixels=0 max_composite_scene_replay_command_region_pairs=0 max_composite_scene_replay_scene_scan_pairs=0 max_composite_scene_replay_pending_checkpoints=0 max_composite_scene_replay_host_cpu_ns=0 max_composite_scene_replay_commands_considered=0 max_composite_scene_replay_commands_executed=0 max_composite_scene_replay_draw_calls=0 max_composite_scene_replay_texture_binds=0 max_composite_scene_replay_scene_vbo_uploads=0 max_composite_scene_replay_scene_vbo_upload_bytes=0")
                .expect("appended timing coverage and max-effect fields")
                ,
            "event=effect_gpu_timing frame_id=120 scope=31 total_ns=281400 capture_ns=41200 normalize_ns=0 blur_downsample_ns=78300 blur_upsample_ns=109700 fragment_ns=0 blend_ns=0 mask_ns=0 composite_ns=52200 postprocess_ns=0 timed_passes=6 dropped_passes=0 capture_pixels=640 normalize_pixels=0 blur_downsample_pixels=320 blur_upsample_pixels=160 fragment_pixels=0 blend_pixels=0 mask_pixels=0 composite_pixels=640 postprocess_pixels=0 query_pool_capacity=4608 query_pool_high_water=14 dropped_spans=0 disjoint_invalidated_spans=0 scene_capture_ns=0 surface_capture_ns=0 replay_capture_ns=0 framebuffer_capture_ns=0 framebuffer_blit_capture_ns=0 framebuffer_shader_copy_capture_ns=0 checkpoint_capture_ns=0 scene_capture_passes=0 surface_capture_passes=0 replay_capture_passes=0 framebuffer_capture_passes=0 framebuffer_blit_capture_passes=0 framebuffer_shader_copy_capture_passes=0 checkpoint_capture_passes=3 scene_capture_pixels=0 surface_capture_pixels=0 replay_capture_pixels=0 framebuffer_capture_pixels=0 framebuffer_blit_capture_pixels=0 framebuffer_shader_copy_capture_pixels=0 checkpoint_capture_pixels=0 capture_execution_summary_available=0 capture_execution_pixels=0 scene_capture_execution_pixels=0 surface_capture_execution_pixels=0 replay_capture_execution_pixels=0 framebuffer_capture_execution_pixels=0 framebuffer_shader_copy_capture_execution_pixels=0 checkpoint_capture_execution_pixels=0 replay_capture_execution_passes=0 framebuffer_capture_execution_passes=0 checkpoint_capture_execution_passes=2 replay_capture_commands=0 checkpoint_dependency_edges=0 replay_capture_materialization_rects=0 replay_capture_execution_regions=0 replay_capture_disjoint_overflows=0 replay_capture_command_region_pairs=0 replay_capture_scene_scan_pairs=0 replay_capture_planner_commands_visited=0 replay_capture_planner_commands_drawable=0 replay_capture_commands_executed=0 replay_capture_draw_calls=0 replay_capture_host_cpu_ns=0 replay_capture_selection_cpu_ns=0 replay_capture_visibility_cpu_ns=0 replay_capture_draw_submit_cpu_ns=0 checkpoint_cache_hits=0 checkpoint_cache_full_refreshes=0 checkpoint_cache_zero_copy_hits=0 checkpoint_cache_update_pixels=0 checkpoint_cache_domain_pixels=0 checkpoint_cache_saved_pixels=0 replay_capture_cache_hits=0 replay_capture_cache_full_refreshes=0 replay_capture_cache_zero_copy_hits=0 replay_capture_cache_update_pixels=0 replay_capture_cache_domain_pixels=0 replay_capture_cache_saved_pixels=0 checkpoint_causal_proven_unchanged=0 checkpoint_causal_unproven=0 checkpoint_causal_dependency_changed=0 checkpoint_causal_scene_prefix_changed=0 checkpoint_cache_entries=0 checkpoint_cache_bytes=0 max_capture_pass_ns=0 max_capture_pass_id=0 max_capture_instance_id=0 max_capture_kind=none max_capture_mode=none max_capture_pixels=0 max_capture_checkpoint_count=0 max_capture_execution_pixels=0 max_capture_materialization_rects=0 max_capture_execution_regions=0 max_capture_disjoint_overflow=0 max_capture_replay_commands=0 max_capture_command_region_pairs=0 max_capture_scene_commands=0 max_capture_scene_scan_pairs=0 max_capture_planner_commands_visited=0 max_capture_planner_commands_drawable=0 max_capture_commands_executed=0 max_capture_draw_calls=0 max_capture_host_cpu_ns=0 max_capture_selection_cpu_ns=0 max_capture_visibility_cpu_ns=0 max_capture_draw_submit_cpu_ns=0",
        );
}

#[test]
fn timing_ownership_closes_on_error_path() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    let pass = state
        .begin_pass(scope, pass_metadata(7, RenderPassKind::Composite, 64, None))
        .expect("pass slot");
    let free_before = state.free_slot_count();
    let simulated_error = true;
    if simulated_error {
        assert!(state.finish(pass));
    }
    assert_eq!(state.pending_span_count(), 1);
    assert_eq!(state.free_slot_count(), free_before);
}

#[test]
fn teardown_deletes_each_query_object_once() {
    let mut profiler = EffectGpuProfiler::active_for_test(3);
    assert_eq!(profiler.allocated_query_count_for_test(), 6);
    assert_eq!(profiler.destroy_for_test(), 6);
    assert_eq!(profiler.destroy_for_test(), 0);
}

#[test]
fn gpu_timing_gate_requires_exact_one() {
    assert!(!gpu_timing_requested(None));
    assert!(!gpu_timing_requested(Some(OsStr::new(""))));
    assert!(!gpu_timing_requested(Some(OsStr::new("0"))));
    assert!(!gpu_timing_requested(Some(OsStr::new("true"))));
    assert!(gpu_timing_requested(Some(OsStr::new("1"))));
}

#[test]
fn query_counter_bits_uses_query_target_api() {
    let _lock = QUERYIV_TEST_LOCK.lock().expect("queryiv test lock");
    reset_queryiv_calls();
    let functions = QueryTargetFunctions::load_with(|name| {
        (name == "glGetQueryiv").then_some(fake_core_get_queryiv as *const c_void)
    });

    assert_eq!(functions.counter_bits(TimestampQueryPath::Core), Ok(64));
    assert_eq!(CORE_QUERYIV_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(
        CORE_QUERYIV_TARGET.load(Ordering::Relaxed) as u32,
        glow::TIMESTAMP
    );
    assert_eq!(
        CORE_QUERYIV_PNAME.load(Ordering::Relaxed) as u32,
        glow::QUERY_COUNTER_BITS
    );
    assert_eq!(EXT_QUERYIV_CALLS.load(Ordering::Relaxed), 0);
}

#[test]
fn missing_query_target_function_degrades_without_gl_work() {
    let _lock = QUERYIV_TEST_LOCK.lock().expect("queryiv test lock");
    reset_queryiv_calls();
    let functions = QueryTargetFunctions::load_with(|_| None);

    assert_eq!(
        select_timestamp_path(
            TimestampCapabilityInfo {
                embedded: true,
                major: 3,
                minor: 0,
                has_ext: true,
                has_arb: false,
            },
            functions,
        ),
        Err("timestamp-query-counter-function-unavailable")
    );
    assert_eq!(CORE_QUERYIV_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(EXT_QUERYIV_CALLS.load(Ordering::Relaxed), 0);
}

#[test]
fn ext_capability_uses_ext_query_target_when_core_is_unavailable() {
    let _lock = QUERYIV_TEST_LOCK.lock().expect("queryiv test lock");
    reset_queryiv_calls();
    let functions = QueryTargetFunctions::load_with(|name| {
        (name == "glGetQueryivEXT").then_some(fake_ext_get_queryiv as *const c_void)
    });

    assert_eq!(
        select_timestamp_path(
            TimestampCapabilityInfo {
                embedded: false,
                major: 3,
                minor: 3,
                has_ext: true,
                has_arb: false,
            },
            functions,
        ),
        Ok(TimestampQueryPath::Ext)
    );
    assert_eq!(CORE_QUERYIV_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(EXT_QUERYIV_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(
        EXT_QUERYIV_TARGET.load(Ordering::Relaxed) as u32,
        GL_TIMESTAMP_EXT
    );
    assert_eq!(
        EXT_QUERYIV_PNAME.load(Ordering::Relaxed) as u32,
        GL_QUERY_COUNTER_BITS_EXT
    );
}

#[test]
fn desktop_core_capability_uses_core_query_target_function() {
    let _lock = QUERYIV_TEST_LOCK.lock().expect("queryiv test lock");
    reset_queryiv_calls();
    let functions = QueryTargetFunctions::load_with(|name| {
        (name == "glGetQueryiv").then_some(fake_core_get_queryiv as *const c_void)
    });

    assert_eq!(
        select_timestamp_path(
            TimestampCapabilityInfo {
                embedded: false,
                major: 3,
                minor: 3,
                has_ext: false,
                has_arb: false,
            },
            functions,
        ),
        Ok(TimestampQueryPath::Core)
    );
    assert_eq!(CORE_QUERYIV_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(EXT_QUERYIV_CALLS.load(Ordering::Relaxed), 0);

    reset_queryiv_calls();
    assert_eq!(
        select_timestamp_path(
            TimestampCapabilityInfo {
                embedded: false,
                major: 3,
                minor: 2,
                has_ext: false,
                has_arb: true,
            },
            functions,
        ),
        Ok(TimestampQueryPath::Core)
    );
    assert_eq!(CORE_QUERYIV_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(EXT_QUERYIV_CALLS.load(Ordering::Relaxed), 0);
}

#[test]
fn disjoint_before_new_graph_invalidates_pending_measurements() {
    let mut state = TimingState::active_for_test(2);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    assert!(state.finish(scope.total));

    assert!(observe_disjoint(&mut state, true));
    assert_eq!(state.pending_span_count(), 0);
    assert_eq!(state.free_slot_count(), 2);
    assert_eq!(state.aggregate_count_for_test(), 0);
    assert_eq!(state.disjoint_invalidated_span_count(), 1);
    assert_eq!(state.poll_front(true, Some((100, 140))), PollOutcome::Empty);
    assert!(observe_disjoint(&mut state, true));
    assert_eq!(state.free_slot_count(), 2);
    assert_eq!(state.disjoint_invalidated_span_count(), 1);
}

#[test]
fn available_result_requires_disjoint_validation_before_read() {
    let mut state = TimingState::active_for_test(1);
    let scope = state.begin_scope(Some(120)).expect("scope slot");
    assert!(state.finish(scope.total));

    assert_eq!(
        collection_action(true, true, true),
        CollectionAction::InvalidateDisjoint
    );
    if collection_action(true, true, true) == CollectionAction::InvalidateDisjoint {
        observe_disjoint(&mut state, true);
    }
    assert_eq!(state.read_count_for_test(), 0);
    assert_eq!(state.pending_span_count(), 0);
}
