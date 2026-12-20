use super::*;

pub(super) fn max_capture_replay_detail_available(record: &GpuTimingRecord) -> bool {
    record.max_capture_pass.is_some_and(|pass| {
        pass.mode == CaptureTimingMode::Replay && pass.replay_execution.is_some()
    })
}

pub(super) const fn render_pass_kind_name(kind: RenderPassKind) -> &'static str {
    match kind {
        RenderPassKind::SceneCapture => "scene",
        RenderPassKind::SurfaceCapture => "surface",
        RenderPassKind::NormalizeInput => "normalize",
        RenderPassKind::DualKawaseDownsample => "kawase_down",
        RenderPassKind::DualKawaseUpsample => "kawase_up",
        RenderPassKind::GaussianDownsample => "gaussian_down",
        RenderPassKind::GaussianHorizontal => "gaussian_h",
        RenderPassKind::GaussianVertical => "gaussian_v",
        RenderPassKind::Fragment => "fragment",
        RenderPassKind::Blend => "blend",
        RenderPassKind::Mask => "mask",
        RenderPassKind::Composite => "composite",
        RenderPassKind::OutputPostProcess => "postprocess",
    }
}

pub(super) fn format_checkpoint_replay_command_event(
    event: CheckpointReplayCommandGpuTimingEvent,
) -> String {
    let metadata = event.metadata;
    let surface = metadata.surface;
    let resource = metadata.resource;
    format!(
        "event=checkpoint_replay_command_gpu_timing frame_id={} scope={} owner_pass_id={} owner_instance_id={} owner_kind={} checkpoint_count={} command_index={} layer={} layer_id={} sampling={} planned_clips={} draw_calls={} vertex_count={} surface_id={} surface_generation={} commit_sequence={} buffer_id={} buffer_source={} buffer_width={} buffer_height={} render_backend={} dmabuf_fourcc={} dmabuf_plane_count={} dmabuf_plane0_modifier={} resource_present={} resource_egl_image_backed={} resource_generation={} resource_dmabuf_backed={} resource_dmabuf_buffer_id={} resource_shm_synced_commit={} surface_resource_buffer_match={} gpu_ns={} host_cpu_ns={} execute_host_cpu_ns={} begin_query_submit_host_cpu_ns={} end_query_submit_host_cpu_ns={}",
        event
            .frame_id
            .map_or_else(|| "unknown".to_owned(), |id| id.to_string()),
        event.scope_id,
        metadata.owner_pass_id,
        metadata.owner_instance_id,
        render_pass_kind_name(metadata.owner_kind),
        metadata.checkpoint_count,
        metadata.command_index,
        metadata.layer.as_str(),
        metadata.layer_id,
        metadata.sampling.as_str(),
        metadata.planned_clip_count,
        event.draw_calls,
        metadata.vertex_count,
        surface.map_or(0, |identity| identity.surface_id),
        surface.map_or(0, |identity| identity.generation),
        surface.map_or(0, |identity| identity.commit_sequence),
        surface.map_or(0, |identity| identity.buffer_id),
        surface.map_or("none", |identity| identity.buffer_source.as_str()),
        surface.map_or(0, |identity| identity.buffer_width),
        surface.map_or(0, |identity| identity.buffer_height),
        surface.map_or("none", |identity| identity.render_backend.as_str()),
        surface
            .and_then(|identity| identity.dmabuf_fourcc)
            .map_or_else(|| "none".to_owned(), |value| value.to_string()),
        surface.map_or(0, |identity| identity.dmabuf_plane_count),
        surface
            .and_then(|identity| identity.dmabuf_plane0_modifier)
            .map_or_else(|| "none".to_owned(), |value| value.to_string()),
        usize::from(resource.is_some_and(|identity| identity.resource_present)),
        usize::from(resource.is_some_and(|identity| identity.resource_egl_image_backed)),
        resource.map_or(0, |identity| identity.resource_generation),
        usize::from(resource.is_some_and(|identity| identity.resource_dmabuf_backed)),
        resource.map_or(0, |identity| identity.resource_dmabuf_buffer_id),
        resource
            .and_then(|identity| identity.resource_shm_synced_commit)
            .map_or_else(|| "none".to_owned(), |commit| commit.to_string()),
        metadata.surface_resource_buffer_match.as_str(),
        event.gpu_ns,
        event.host.total_host_cpu_ns,
        event.host.execute_host_cpu_ns,
        event.host.begin_query_submit_host_cpu_ns,
        event.host.end_query_submit_host_cpu_ns,
    )
}

pub(super) fn format_gpu_timing_line(record: &GpuTimingRecord) -> String {
    // Compatibility: checkpoint_cache_budget_bytes remains the historical global pool hard cap.
    let checkpoint_admission = record.checkpoint_cache_admission;
    let capture_ns = record.capture_ns();
    let capture_pixels = record.pixels[TimingCategory::SceneCapture.index()]
        .saturating_add(record.pixels[TimingCategory::SurfaceCapture.index()]);
    let field = |values: &[u64; 10], category: TimingCategory| values[category.index()];
    let max_capture_pass_id = record.max_capture_pass.map_or(0, |pass| pass.pass_id);
    let max_capture_instance_id = record.max_capture_pass.map_or(0, |pass| pass.instance_id);
    let max_capture_kind = record
        .max_capture_pass
        .map_or("none", |pass| match pass.kind {
            RenderPassKind::SceneCapture => "scene",
            RenderPassKind::SurfaceCapture => "surface",
            _ => "none",
        });
    let max_capture_mode = record
        .max_capture_pass
        .map_or("none", |pass| pass.mode.as_str());
    let max_capture_pass_ns = record.max_capture_pass.map_or(0, |pass| pass.duration_ns);
    let max_capture_pixels = record.max_capture_pass.map_or(0, |pass| pass.effect_pixels);
    let max_capture_checkpoint_count = record
        .max_capture_pass
        .map_or(0, |pass| pass.checkpoint_count);
    let max_replay_detail = record
        .max_capture_pass
        .and_then(|pass| pass.replay_execution);
    let max_capture_execution_pixels =
        max_replay_detail.map_or(0, |detail| detail.execution_pixels);
    let max_capture_materialization_rects =
        max_replay_detail.map_or(0, |detail| detail.materialization_rects);
    let max_capture_execution_regions =
        max_replay_detail.map_or(0, |detail| detail.execution_regions);
    let max_capture_disjoint_overflow =
        max_replay_detail.map_or(0, |detail| usize::from(detail.disjoint_overflowed));
    let max_capture_replay_commands =
        max_replay_detail.map_or(0, |detail| detail.candidate_commands);
    let max_capture_command_region_pairs =
        max_replay_detail.map_or(0, |detail| detail.command_region_pairs);
    let max_capture_scene_commands =
        max_replay_detail.map_or(0, |detail| detail.scene_commands_total);
    let max_capture_scene_scan_pairs =
        max_replay_detail.map_or(0, |detail| detail.scene_scan_pairs);
    let max_capture_planner_commands_visited =
        max_replay_detail.map_or(0, |detail| detail.planner_commands_visited);
    let max_capture_planner_commands_drawable =
        max_replay_detail.map_or(0, |detail| detail.planner_commands_drawable);
    let max_capture_commands_executed =
        max_replay_detail.map_or(0, |detail| detail.commands_executed);
    let max_capture_draw_calls = max_replay_detail.map_or(0, |detail| detail.draw_calls);
    let max_capture_host_cpu_ns = max_replay_detail.map_or(0, |detail| detail.host_cpu_ns);
    let max_capture_selection_cpu_ns =
        max_replay_detail.map_or(0, |detail| detail.selection_cpu_ns);
    let max_capture_visibility_cpu_ns =
        max_replay_detail.map_or(0, |detail| detail.visibility_cpu_ns);
    let max_capture_draw_submit_cpu_ns =
        max_replay_detail.map_or(0, |detail| detail.draw_submit_cpu_ns);
    let max_effect_pass_ns = record.max_effect_pass.map_or(0, |pass| pass.duration_ns);
    let max_effect_pass_id = record.max_effect_pass.map_or(0, |pass| pass.pass_id);
    let max_effect_instance_id = record.max_effect_pass.map_or(0, |pass| pass.instance_id);
    let max_effect_kind = record
        .max_effect_pass
        .map_or("none", |pass| render_pass_kind_name(pass.kind));
    let max_effect_capture_mode = record.max_effect_pass.map_or("none", |pass| {
        pass.capture_mode.map_or("none", |mode| mode.as_str())
    });
    let max_effect_pixels = record.max_effect_pass.map_or(0, |pass| pass.effect_pixels);
    let max_effect_damage_rects = record
        .max_effect_pass
        .map_or(0, |pass| pass.damage_rect_count);
    let max_effect_damage_bbox_pixels = record
        .max_effect_pass
        .map_or(0, |pass| pass.damage_bbox_pixels);
    let max_effect_target_width = record.max_effect_pass.map_or(0, |pass| pass.target_width);
    let max_effect_target_height = record.max_effect_pass.map_or(0, |pass| pass.target_height);
    let graph_gap = if record.graph_gap_attribution_available {
        record.max_graph_gap
    } else {
        GraphGapTiming::unavailable()
    };
    let graph_gap_after = graph_gap.after;
    let graph_gap_before = graph_gap.before;
    let max_composite_scene_replay_gpu_ns = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.duration_ns);
    let max_composite_scene_replay_pass_id = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.owner_pass_id);
    let max_composite_scene_replay_instance_id = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.owner_instance_id);
    let max_composite_scene_replay_command_start = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.command_start);
    let max_composite_scene_replay_command_end = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.command_end);
    let max_composite_scene_replay_command_count = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.command_count);
    let max_composite_scene_replay_scene_commands = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.scene_commands_total);
    let max_composite_scene_replay_active_work_rects = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.active_work_rects);
    let max_composite_scene_replay_active_work_pixels = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.active_work_pixels);
    let max_composite_scene_replay_command_region_pairs = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.command_region_pairs);
    let max_composite_scene_replay_scene_scan_pairs = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.scene_scan_pairs);
    let max_composite_scene_replay_pending_checkpoints = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.pending_checkpoint_requirements);
    let max_composite_scene_replay_host_cpu_ns = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.host_cpu_ns);
    let max_composite_scene_replay_commands_considered = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.commands_considered);
    let max_composite_scene_replay_commands_executed = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.commands_executed);
    let max_composite_scene_replay_draw_calls = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.draw_calls);
    let max_composite_scene_replay_texture_binds = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.texture_binds);
    let max_composite_scene_replay_scene_vbo_uploads = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.scene_vbo_uploads);
    let max_composite_scene_replay_scene_vbo_upload_bytes = record
        .max_composite_scene_replay
        .map_or(0, |replay| replay.scene_vbo_upload_bytes);
    let line = format!(
        "event=effect_gpu_timing frame_id={} scope={} scope_role={} total_ns={} capture_ns={} normalize_ns={} blur_downsample_ns={} blur_upsample_ns={} fragment_ns={} blend_ns={} mask_ns={} composite_ns={} postprocess_ns={} timed_passes={} dropped_passes={} capture_pixels={} normalize_pixels={} blur_downsample_pixels={} blur_upsample_pixels={} fragment_pixels={} blend_pixels={} mask_pixels={} composite_pixels={} postprocess_pixels={} query_pool_capacity={} query_pool_high_water={} dropped_spans={} disjoint_invalidated_spans={} scene_capture_ns={} surface_capture_ns={} replay_capture_ns={} framebuffer_capture_ns={} framebuffer_blit_capture_ns={} framebuffer_shader_copy_capture_ns={} checkpoint_capture_ns={} scene_capture_passes={} surface_capture_passes={} replay_capture_passes={} framebuffer_capture_passes={} framebuffer_blit_capture_passes={} framebuffer_shader_copy_capture_passes={} checkpoint_capture_passes={} scene_capture_pixels={} surface_capture_pixels={} replay_capture_pixels={} framebuffer_capture_pixels={} framebuffer_blit_capture_pixels={} framebuffer_shader_copy_capture_pixels={} checkpoint_capture_pixels={} capture_execution_summary_available={} capture_execution_pixels={} scene_capture_execution_pixels={} surface_capture_execution_pixels={} replay_capture_execution_pixels={} framebuffer_capture_execution_pixels={} framebuffer_shader_copy_capture_execution_pixels={} checkpoint_capture_execution_pixels={} replay_capture_execution_passes={} framebuffer_capture_execution_passes={} checkpoint_capture_execution_passes={} replay_capture_commands={} checkpoint_dependency_edges={} replay_capture_materialization_rects={} replay_capture_execution_regions={} replay_capture_disjoint_overflows={} replay_capture_command_region_pairs={} replay_capture_scene_scan_pairs={} replay_capture_planner_commands_visited={} replay_capture_planner_commands_drawable={} replay_capture_commands_executed={} replay_capture_draw_calls={} replay_capture_host_cpu_ns={} replay_capture_selection_cpu_ns={} replay_capture_visibility_cpu_ns={} replay_capture_draw_submit_cpu_ns={} checkpoint_cache_hits={} checkpoint_cache_full_refreshes={} checkpoint_cache_zero_copy_hits={} checkpoint_cache_update_pixels={} checkpoint_cache_domain_pixels={} checkpoint_cache_saved_pixels={} replay_capture_cache_hits={} replay_capture_cache_full_refreshes={} replay_capture_cache_zero_copy_hits={} replay_capture_cache_update_pixels={} replay_capture_cache_domain_pixels={} replay_capture_cache_saved_pixels={} checkpoint_causal_proven_unchanged={} checkpoint_causal_unproven={} checkpoint_causal_dependency_changed={} checkpoint_causal_scene_prefix_changed={} checkpoint_cache_entries={} checkpoint_cache_bytes={} capture_downsample_fusion_candidates={} capture_downsample_fusion_executed={} capture_downsample_fusion_elided_capture_pixels={} capture_downsample_fusion_output_pixels={} capture_downsample_fusion_ineligible={} max_capture_pass_ns={} max_capture_pass_id={} max_capture_instance_id={} max_capture_kind={} max_capture_mode={} max_capture_pixels={} max_capture_checkpoint_count={} max_capture_execution_pixels={} max_capture_materialization_rects={} max_capture_execution_regions={} max_capture_disjoint_overflow={} max_capture_replay_commands={} max_capture_command_region_pairs={} max_capture_scene_commands={} max_capture_scene_scan_pairs={} max_capture_planner_commands_visited={} max_capture_planner_commands_drawable={} max_capture_commands_executed={} max_capture_draw_calls={} max_capture_host_cpu_ns={} max_capture_selection_cpu_ns={} max_capture_visibility_cpu_ns={} max_capture_draw_submit_cpu_ns={}",
        record
            .frame_id
            .map_or_else(|| "unknown".to_owned(), |id| id.to_string()),
        record.scope_id,
        record.scope_role.as_str(),
        record.total_ns,
        capture_ns,
        field(&record.durations_ns, TimingCategory::NormalizeInput),
        field(&record.durations_ns, TimingCategory::DualKawaseDownsample),
        field(&record.durations_ns, TimingCategory::DualKawaseUpsample),
        field(&record.durations_ns, TimingCategory::Fragment),
        field(&record.durations_ns, TimingCategory::Blend),
        field(&record.durations_ns, TimingCategory::Mask),
        field(&record.durations_ns, TimingCategory::Composite),
        field(&record.durations_ns, TimingCategory::OutputPostProcess),
        record.timed_passes,
        record.dropped_passes,
        capture_pixels,
        field(&record.pixels, TimingCategory::NormalizeInput),
        field(&record.pixels, TimingCategory::DualKawaseDownsample),
        field(&record.pixels, TimingCategory::DualKawaseUpsample),
        field(&record.pixels, TimingCategory::Fragment),
        field(&record.pixels, TimingCategory::Blend),
        field(&record.pixels, TimingCategory::Mask),
        field(&record.pixels, TimingCategory::Composite),
        field(&record.pixels, TimingCategory::OutputPostProcess),
        record.query_pool_capacity,
        record.query_pool_high_water,
        record.dropped_spans,
        record.disjoint_invalidated_spans,
        record.scene_capture_ns,
        record.surface_capture_ns,
        record.replay_capture_ns,
        record.framebuffer_capture_ns,
        record.framebuffer_blit_capture_ns,
        record.framebuffer_shader_copy_capture_ns,
        record.checkpoint_capture_ns,
        record.scene_capture_passes,
        record.surface_capture_passes,
        record.replay_capture_passes,
        record.framebuffer_capture_passes,
        record.framebuffer_blit_capture_passes,
        record.framebuffer_shader_copy_capture_passes,
        record.checkpoint_capture_passes,
        record.scene_capture_pixels,
        record.surface_capture_pixels,
        record.replay_capture_pixels,
        record.framebuffer_capture_pixels,
        record.framebuffer_blit_capture_pixels,
        record.framebuffer_shader_copy_capture_pixels,
        record.checkpoint_capture_pixels,
        usize::from(record.capture_execution_summary_available),
        record.capture_execution_pixels,
        record.scene_capture_execution_pixels,
        record.surface_capture_execution_pixels,
        record.replay_capture_execution_pixels,
        record.framebuffer_capture_execution_pixels,
        record.framebuffer_shader_copy_capture_execution_pixels,
        record.checkpoint_capture_execution_pixels,
        record.replay_capture_execution_passes,
        record.framebuffer_capture_execution_passes,
        record.checkpoint_capture_execution_passes,
        record.replay_capture_commands,
        record.checkpoint_dependency_edges,
        record.replay_capture_materialization_rects,
        record.replay_capture_execution_regions,
        record.replay_capture_disjoint_overflows,
        record.replay_capture_command_region_pairs,
        record.replay_capture_scene_scan_pairs,
        record.replay_capture_planner_commands_visited,
        record.replay_capture_planner_commands_drawable,
        record.replay_capture_commands_executed,
        record.replay_capture_draw_calls,
        record.replay_capture_host_cpu_ns,
        record.replay_capture_selection_cpu_ns,
        record.replay_capture_visibility_cpu_ns,
        record.replay_capture_draw_submit_cpu_ns,
        record.checkpoint_cache_hits,
        record.checkpoint_cache_full_refreshes,
        record.checkpoint_cache_zero_copy_hits,
        record.checkpoint_cache_update_pixels,
        record.checkpoint_cache_domain_pixels,
        record.checkpoint_cache_saved_pixels,
        record.replay_capture_cache_hits,
        record.replay_capture_cache_full_refreshes,
        record.replay_capture_cache_zero_copy_hits,
        record.replay_capture_cache_update_pixels,
        record.replay_capture_cache_domain_pixels,
        record.replay_capture_cache_saved_pixels,
        record.checkpoint_causal_proven_unchanged,
        record.checkpoint_causal_unproven,
        record.checkpoint_causal_dependency_changed,
        record.checkpoint_causal_scene_prefix_changed,
        record.checkpoint_cache_entries,
        record.checkpoint_cache_bytes,
        record.capture_downsample_fusion_candidates,
        record.capture_downsample_fusion_executed,
        record.capture_downsample_fusion_elided_capture_pixels,
        record.capture_downsample_fusion_output_pixels,
        record.capture_downsample_fusion_ineligible,
        max_capture_pass_ns,
        max_capture_pass_id,
        max_capture_instance_id,
        max_capture_kind,
        max_capture_mode,
        max_capture_pixels,
        max_capture_checkpoint_count,
        max_capture_execution_pixels,
        max_capture_materialization_rects,
        max_capture_execution_regions,
        max_capture_disjoint_overflow,
        max_capture_replay_commands,
        max_capture_command_region_pairs,
        max_capture_scene_commands,
        max_capture_scene_scan_pairs,
        max_capture_planner_commands_visited,
        max_capture_planner_commands_drawable,
        max_capture_commands_executed,
        max_capture_draw_calls,
        max_capture_host_cpu_ns,
        max_capture_selection_cpu_ns,
        max_capture_visibility_cpu_ns,
        max_capture_draw_submit_cpu_ns,
    );
    let max_gpu_host = record
        .max_effect_pass
        .and_then(|pass| pass.host_timing)
        .unwrap_or_default();
    let max_host_pass = record.diagnostics.max_host_effect_pass;
    let memory = record.diagnostics.gpu_memory;
    let line = format!(
        "{line} effect_graph_host_cpu_ns={} effect_pass_host_cpu_ns={} max_effect_pass_host_cpu_ns={} max_effect_pass_execute_host_cpu_ns={} max_effect_pass_begin_query_host_cpu_ns={} max_effect_pass_end_query_host_cpu_ns={} max_host_effect_pass_cpu_ns={} max_host_effect_pass_id={} max_host_effect_instance_id={} max_host_effect_kind={} max_host_effect_pass_kind={} max_host_effect_pass_gpu_ns={} max_host_effect_pass_execute_cpu_ns={} max_host_effect_pass_begin_query_cpu_ns={} max_host_effect_pass_end_query_cpu_ns={} gpu_stall_diagnostics_enabled={} gpu_memory_info_available={} gpu_memory_current_available_kib={} gpu_memory_eviction_count={} gpu_memory_evicted_kib={} gpu_memory_eviction_delta_known={} gpu_memory_eviction_count_delta={} gpu_memory_evicted_kib_delta={} gpu_memory_sample_host_cpu_ns={}",
        record.diagnostics.effect_graph_host_cpu_ns,
        record.diagnostics.effect_pass_host_cpu_ns,
        max_gpu_host.total_host_ns,
        max_gpu_host.execute_host_ns,
        max_gpu_host.begin_query_submit_host_ns,
        max_gpu_host.end_query_submit_host_ns,
        max_host_pass.map_or(0, |pass| pass.total_host_ns),
        max_host_pass.map_or(0, |pass| pass.pass_id),
        max_host_pass.map_or(0, |pass| pass.instance_id),
        max_host_pass.map_or("none", |pass| render_pass_kind_name(pass.kind)),
        max_host_pass.map_or("none", |pass| render_pass_kind_name(pass.kind)),
        max_host_pass.map_or(0, |pass| pass.gpu_duration_ns),
        max_host_pass.map_or(0, |pass| pass.execute_host_ns),
        max_host_pass.map_or(0, |pass| pass.begin_query_submit_host_ns),
        max_host_pass.map_or(0, |pass| pass.end_query_submit_host_ns),
        usize::from(record.diagnostics.enabled),
        usize::from(memory.gpu_memory_info_available),
        memory.gpu_memory_current_available_kib,
        memory.gpu_memory_eviction_count,
        memory.gpu_memory_evicted_kib,
        usize::from(memory.gpu_memory_eviction_delta_known),
        memory.gpu_memory_eviction_count_delta,
        memory.gpu_memory_evicted_kib_delta,
        memory.gpu_memory_sample_host_cpu_ns,
    );
    let line = format!(
        "{line} max_capture_replay_detail_available={} pass_timed_ns={} graph_unattributed_ns={} max_effect_pass_ns={} max_effect_pass_id={} max_effect_instance_id={} max_effect_kind={} max_effect_capture_mode={} max_effect_pixels={} max_effect_damage_rects={} max_effect_damage_bbox_pixels={} max_effect_target_width={} max_effect_target_height={} graph_gap_attribution_available={} max_graph_gap_ns={} max_graph_gap_position={} max_graph_gap_after_pass_id={} max_graph_gap_after_instance_id={} max_graph_gap_after_kind={} max_graph_gap_after_capture_mode={} max_graph_gap_after_checkpoint_count={} max_graph_gap_before_pass_id={} max_graph_gap_before_instance_id={} max_graph_gap_before_kind={} max_graph_gap_before_capture_mode={} max_graph_gap_before_checkpoint_count={} composite_scene_replay_timing_available={} composite_scene_replay_expected_spans={} composite_scene_replay_resolved_spans={} composite_scene_replay_gpu_ns={} composite_scene_replay_host_cpu_ns={} composite_scene_replay_scene_scan_pairs={} composite_scene_replay_commands_executed={} composite_scene_replay_draw_calls={} composite_scene_replay_texture_binds={} max_composite_scene_replay_gpu_ns={} max_composite_scene_replay_pass_id={} max_composite_scene_replay_instance_id={} max_composite_scene_replay_command_start={} max_composite_scene_replay_command_end={} max_composite_scene_replay_command_count={} max_composite_scene_replay_scene_commands={} max_composite_scene_replay_active_work_rects={} max_composite_scene_replay_active_work_pixels={} max_composite_scene_replay_command_region_pairs={} max_composite_scene_replay_scene_scan_pairs={} max_composite_scene_replay_pending_checkpoints={} max_composite_scene_replay_host_cpu_ns={} max_composite_scene_replay_commands_considered={} max_composite_scene_replay_commands_executed={} max_composite_scene_replay_draw_calls={} max_composite_scene_replay_texture_binds={} max_composite_scene_replay_scene_vbo_uploads={} max_composite_scene_replay_scene_vbo_upload_bytes={} checkpoint_cache_candidates={} checkpoint_cache_candidates_considered={} checkpoint_cache_resident_candidates={} checkpoint_cache_new_admissions={} checkpoint_cache_skipped_entry_limit={} checkpoint_cache_skipped_graph_peak_unknown={} checkpoint_cache_skipped_graph_pressure={} checkpoint_cache_skipped_budget={} checkpoint_cache_skipped_size={} checkpoint_cache_skipped_allocation={} checkpoint_cache_skipped_budget_bytes={} checkpoint_cache_graph_peak_known={} checkpoint_cache_graph_peak_bytes={} checkpoint_cache_base_checked_out_bytes={} checkpoint_cache_budget_bytes={} checkpoint_cache_additional_budget_needed_bytes={} checkpoint_cache_additional_budget_needed_known={} checkpoint_cache_cleared_for_graph_pressure={} effect_resource_hard_budget_bytes={} checkpoint_cache_soft_budget_bytes={} checkpoint_cache_bytes_at_admission={} checkpoint_cache_skipped_hard_budget={} checkpoint_cache_skipped_hard_budget_bytes={} checkpoint_cache_skipped_soft_budget={} checkpoint_cache_skipped_soft_budget_bytes={} checkpoint_cache_additional_checkpoint_budget_needed_for_all_candidates_bytes={} checkpoint_cache_additional_checkpoint_budget_needed_known={}",
        usize::from(max_capture_replay_detail_available(record)),
        record.pass_timed_ns(),
        record.graph_unattributed_ns(),
        max_effect_pass_ns,
        max_effect_pass_id,
        max_effect_instance_id,
        max_effect_kind,
        max_effect_capture_mode,
        max_effect_pixels,
        max_effect_damage_rects,
        max_effect_damage_bbox_pixels,
        max_effect_target_width,
        max_effect_target_height,
        usize::from(record.graph_gap_attribution_available),
        graph_gap.duration_ns,
        graph_gap.position.as_str(),
        graph_gap_after.map_or(0, |boundary| boundary.pass_id),
        graph_gap_after.map_or(0, |boundary| boundary.instance_id),
        graph_gap_after.map_or("none", |boundary| render_pass_kind_name(boundary.kind)),
        graph_gap_after
            .and_then(|boundary| boundary.capture_mode)
            .map_or("none", CaptureTimingMode::as_str),
        graph_gap_after.map_or(0, |boundary| boundary.checkpoint_count),
        graph_gap_before.map_or(0, |boundary| boundary.pass_id),
        graph_gap_before.map_or(0, |boundary| boundary.instance_id),
        graph_gap_before.map_or("none", |boundary| render_pass_kind_name(boundary.kind)),
        graph_gap_before
            .and_then(|boundary| boundary.capture_mode)
            .map_or("none", CaptureTimingMode::as_str),
        graph_gap_before.map_or(0, |boundary| boundary.checkpoint_count),
        usize::from(record.composite_scene_replay_timing_available),
        record.composite_scene_replay_expected_spans,
        record.composite_scene_replay_resolved_spans,
        record.composite_scene_replay_gpu_ns,
        record.composite_scene_replay_host_cpu_ns,
        record.composite_scene_replay_scene_scan_pairs,
        record.composite_scene_replay_commands_executed,
        record.composite_scene_replay_draw_calls,
        record.composite_scene_replay_texture_binds,
        max_composite_scene_replay_gpu_ns,
        max_composite_scene_replay_pass_id,
        max_composite_scene_replay_instance_id,
        max_composite_scene_replay_command_start,
        max_composite_scene_replay_command_end,
        max_composite_scene_replay_command_count,
        max_composite_scene_replay_scene_commands,
        max_composite_scene_replay_active_work_rects,
        max_composite_scene_replay_active_work_pixels,
        max_composite_scene_replay_command_region_pairs,
        max_composite_scene_replay_scene_scan_pairs,
        max_composite_scene_replay_pending_checkpoints,
        max_composite_scene_replay_host_cpu_ns,
        max_composite_scene_replay_commands_considered,
        max_composite_scene_replay_commands_executed,
        max_composite_scene_replay_draw_calls,
        max_composite_scene_replay_texture_binds,
        max_composite_scene_replay_scene_vbo_uploads,
        max_composite_scene_replay_scene_vbo_upload_bytes,
        checkpoint_admission.candidates_total,
        checkpoint_admission.candidates_considered,
        checkpoint_admission.resident_candidates,
        checkpoint_admission.newly_admitted_candidates,
        checkpoint_admission.skipped_entry_limit,
        checkpoint_admission.skipped_graph_peak_unknown,
        checkpoint_admission.skipped_graph_pressure,
        checkpoint_admission.skipped_budget,
        checkpoint_admission.skipped_size,
        checkpoint_admission.skipped_allocation,
        checkpoint_admission.skipped_budget_bytes,
        usize::from(checkpoint_admission.graph_peak_known),
        checkpoint_admission.graph_peak_bytes,
        checkpoint_admission.base_checked_out_bytes,
        checkpoint_admission.budget_bytes,
        checkpoint_admission.additional_budget_needed_for_all_candidates_bytes,
        usize::from(checkpoint_admission.additional_budget_needed_known),
        usize::from(checkpoint_admission.cache_cleared_for_graph_pressure),
        checkpoint_admission.hard_budget_bytes,
        checkpoint_admission.checkpoint_cache_soft_budget_bytes,
        checkpoint_admission.checkpoint_cache_bytes_at_admission,
        checkpoint_admission.skipped_hard_budget,
        checkpoint_admission.skipped_hard_budget_bytes,
        checkpoint_admission.skipped_checkpoint_budget,
        checkpoint_admission.skipped_checkpoint_budget_bytes,
        checkpoint_admission.additional_checkpoint_budget_needed_for_all_candidates_bytes,
        usize::from(checkpoint_admission.additional_checkpoint_budget_needed_known),
    );
    let checkpoint_max = record.max_checkpoint_scene_replay;
    let checkpoint_line = format!(
        "{line} checkpoint_scene_replay_timing_available={} checkpoint_scene_replay_expected_spans={} checkpoint_scene_replay_resolved_spans={} checkpoint_scene_replay_gpu_ns={} checkpoint_scene_replay_host_cpu_ns={} checkpoint_scene_replay_scene_scan_pairs={} checkpoint_scene_replay_commands_executed={} checkpoint_scene_replay_draw_calls={} checkpoint_scene_replay_texture_binds={} max_checkpoint_scene_replay_gpu_ns={} max_checkpoint_scene_replay_pass_id={} max_checkpoint_scene_replay_instance_id={} max_checkpoint_scene_replay_kind={} max_checkpoint_scene_replay_checkpoint_count={} max_checkpoint_scene_replay_command_start={} max_checkpoint_scene_replay_command_end={} max_checkpoint_scene_replay_command_count={} max_checkpoint_scene_replay_scene_commands={} max_checkpoint_scene_replay_active_work_rects={} max_checkpoint_scene_replay_active_work_pixels={} max_checkpoint_scene_replay_command_region_pairs={} max_checkpoint_scene_replay_scene_scan_pairs={} max_checkpoint_scene_replay_pending_checkpoints={} max_checkpoint_scene_replay_host_cpu_ns={} max_checkpoint_scene_replay_commands_considered={} max_checkpoint_scene_replay_commands_executed={} max_checkpoint_scene_replay_draw_calls={} max_checkpoint_scene_replay_texture_binds={} max_checkpoint_scene_replay_scene_vbo_uploads={} max_checkpoint_scene_replay_scene_vbo_upload_bytes={} graph_residual_attribution_available={} scene_replay_attributed_ns={} graph_residual_unattributed_ns={}",
        usize::from(record.checkpoint_scene_replay_timing_available),
        record.checkpoint_scene_replay_expected_spans,
        record.checkpoint_scene_replay_resolved_spans,
        record.checkpoint_scene_replay_gpu_ns,
        record.checkpoint_scene_replay_host_cpu_ns,
        record.checkpoint_scene_replay_scene_scan_pairs,
        record.checkpoint_scene_replay_commands_executed,
        record.checkpoint_scene_replay_draw_calls,
        record.checkpoint_scene_replay_texture_binds,
        checkpoint_max.map_or(0, |replay| replay.duration_ns),
        checkpoint_max.map_or(0, |replay| replay.owner_pass_id),
        checkpoint_max.map_or(0, |replay| replay.owner_instance_id),
        checkpoint_max.map_or("none", |replay| render_pass_kind_name(replay.kind)),
        checkpoint_max.map_or(0, |replay| replay.checkpoint_count),
        checkpoint_max.map_or(0, |replay| replay.command_start),
        checkpoint_max.map_or(0, |replay| replay.command_end),
        checkpoint_max.map_or(0, |replay| replay.command_count),
        checkpoint_max.map_or(0, |replay| replay.scene_commands_total),
        checkpoint_max.map_or(0, |replay| replay.active_work_rects),
        checkpoint_max.map_or(0, |replay| replay.active_work_pixels),
        checkpoint_max.map_or(0, |replay| replay.command_region_pairs),
        checkpoint_max.map_or(0, |replay| replay.scene_scan_pairs),
        checkpoint_max.map_or(0, |replay| replay.pending_checkpoint_requirements),
        checkpoint_max.map_or(0, |replay| replay.host_cpu_ns),
        checkpoint_max.map_or(0, |replay| replay.commands_considered),
        checkpoint_max.map_or(0, |replay| replay.commands_executed),
        checkpoint_max.map_or(0, |replay| replay.draw_calls),
        checkpoint_max.map_or(0, |replay| replay.texture_binds),
        checkpoint_max.map_or(0, |replay| replay.scene_vbo_uploads),
        checkpoint_max.map_or(0, |replay| replay.scene_vbo_upload_bytes),
        usize::from(record.graph_residual_attribution_available),
        record.scene_replay_attributed_ns,
        record.graph_residual_unattributed_ns,
    );
    format!(
        "{checkpoint_line} checkpoint_replay_command_timing_enabled={} checkpoint_replay_command_timing_available={} checkpoint_replay_command_budget_limit={} checkpoint_replay_command_budget_reserved={} checkpoint_replay_command_budget_exhausted={} checkpoint_replay_command_expected_spans={} checkpoint_replay_command_resolved_spans={} checkpoint_replay_command_gpu_ns={} checkpoint_replay_command_host_cpu_ns={} checkpoint_replay_command_residual_available={} checkpoint_replay_command_residual_ns={} max_checkpoint_replay_command_gpu_ns={} max_checkpoint_replay_command_host_cpu_ns={} max_checkpoint_replay_command_owner_pass_id={} max_checkpoint_replay_command_owner_instance_id={} max_checkpoint_replay_command_owner_kind={} max_checkpoint_replay_command_checkpoint_count={} max_checkpoint_replay_command_index={} max_checkpoint_replay_command_layer={} max_checkpoint_replay_command_layer_id={} max_checkpoint_replay_command_sampling={} max_checkpoint_replay_command_planned_clips={} max_checkpoint_replay_command_draw_calls={} max_checkpoint_replay_command_vertex_count={} max_checkpoint_replay_command_surface_id={} max_checkpoint_replay_command_surface_generation={} max_checkpoint_replay_command_commit_sequence={} max_checkpoint_replay_command_buffer_id={} max_checkpoint_replay_command_buffer_source={} max_checkpoint_replay_command_buffer_width={} max_checkpoint_replay_command_buffer_height={} max_checkpoint_replay_command_render_backend={} max_checkpoint_replay_command_dmabuf_fourcc={} max_checkpoint_replay_command_dmabuf_plane_count={} max_checkpoint_replay_command_dmabuf_plane0_modifier={} max_checkpoint_replay_command_resource_present={} max_checkpoint_replay_command_resource_egl_image_backed={} max_checkpoint_replay_command_resource_generation={} max_checkpoint_replay_command_resource_dmabuf_backed={} max_checkpoint_replay_command_resource_dmabuf_buffer_id={} max_checkpoint_replay_command_resource_shm_synced_commit={} max_checkpoint_replay_command_surface_resource_buffer_match={} max_checkpoint_replay_command_execute_host_cpu_ns={} max_checkpoint_replay_command_begin_query_host_cpu_ns={} max_checkpoint_replay_command_end_query_host_cpu_ns={}",
        usize::from(record.checkpoint_replay_command_timing_enabled),
        usize::from(record.checkpoint_replay_command_timing_available),
        record.checkpoint_replay_command_budget_limit,
        record.checkpoint_replay_command_budget_reserved,
        usize::from(record.checkpoint_replay_command_budget_exhausted),
        record.checkpoint_replay_command_expected_spans,
        record.checkpoint_replay_command_resolved_spans,
        record.checkpoint_replay_command_gpu_ns,
        record.checkpoint_replay_command_host_cpu_ns,
        usize::from(record.checkpoint_replay_command_residual_available),
        record.checkpoint_replay_command_residual_ns,
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.gpu_ns),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.host.total_host_cpu_ns),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.metadata.owner_pass_id),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.metadata.owner_instance_id),
        record
            .max_checkpoint_replay_command
            .map_or("none", |max| render_pass_kind_name(
                max.event.metadata.owner_kind
            )),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.metadata.checkpoint_count),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.metadata.command_index),
        record
            .max_checkpoint_replay_command
            .map_or("none", |max| max.event.metadata.layer.as_str()),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.metadata.layer_id),
        record
            .max_checkpoint_replay_command
            .map_or("none", |max| max.event.metadata.sampling.as_str()),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.metadata.planned_clip_count),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.draw_calls),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.metadata.vertex_count),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .map_or(0, |surface| surface.surface_id),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .map_or(0, |surface| surface.generation),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .map_or(0, |surface| surface.commit_sequence),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .map_or(0, |surface| surface.buffer_id),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .map_or("none", |surface| surface.buffer_source.as_str()),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .map_or(0, |surface| surface.buffer_width),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .map_or(0, |surface| surface.buffer_height),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .map_or("none", |surface| surface.render_backend.as_str()),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .and_then(|surface| surface.dmabuf_fourcc)
            .map_or_else(|| "none".to_owned(), |fourcc| fourcc.to_string()),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .map_or(0, |surface| surface.dmabuf_plane_count),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.surface)
            .and_then(|surface| surface.dmabuf_plane0_modifier)
            .map_or_else(|| "none".to_owned(), |modifier| modifier.to_string()),
        usize::from(
            record
                .max_checkpoint_replay_command
                .and_then(|max| max.event.metadata.resource)
                .is_some_and(|resource| resource.resource_present)
        ),
        usize::from(
            record
                .max_checkpoint_replay_command
                .and_then(|max| max.event.metadata.resource)
                .is_some_and(|resource| resource.resource_egl_image_backed)
        ),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.resource)
            .map_or(0, |resource| resource.resource_generation),
        usize::from(
            record
                .max_checkpoint_replay_command
                .and_then(|max| max.event.metadata.resource)
                .is_some_and(|resource| resource.resource_dmabuf_backed)
        ),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.resource)
            .map_or(0, |resource| resource.resource_dmabuf_buffer_id),
        record
            .max_checkpoint_replay_command
            .and_then(|max| max.event.metadata.resource)
            .and_then(|resource| resource.resource_shm_synced_commit)
            .map_or_else(|| "none".to_owned(), |commit| commit.to_string()),
        record
            .max_checkpoint_replay_command
            .map_or("not_applicable", |max| max
                .event
                .metadata
                .surface_resource_buffer_match
                .as_str()),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.host.execute_host_cpu_ns),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.host.begin_query_submit_host_cpu_ns),
        record
            .max_checkpoint_replay_command
            .map_or(0, |max| max.event.host.end_query_submit_host_cpu_ns),
    )
}
