use super::*;
use oblivion_one::window_lifecycle_animation::{LifecycleFrameSnapshot, LifecycleRenderFallbacks};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativePresentResult {
    Noop,
    AsyncSubmitted {
        token: u64,
        framebuffer_id: u32,
        transaction_id: Option<OutputTransactionId>,
    },
    Immediate,
}

#[derive(Debug, Default)]
pub(crate) struct NativePageFlipDrain {
    pub(crate) completion: Option<DrmPresentationEvent>,
    pub(crate) deferred_promotion_token: Option<u64>,
    pub(crate) mismatched_events: u64,
    pub(crate) stale_events: u64,
    pub(crate) last_mismatch: Option<(u64, u64)>,
    pub(crate) last_stale_token: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeScanoutKind {
    AtomicEglGbmExplicit,
    NativeEglGbmOpaqueCompatibility,
    GbmCpuWritePageFlip,
    DumbFramebuffer,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeScanoutBufferSnapshot {
    pub(crate) backend: NativeScanoutKind,
    pub(crate) capacity: Option<usize>,
    pub(crate) current: Option<usize>,
    pub(crate) pending: Option<usize>,
    pub(crate) ready: Option<usize>,
    pub(crate) free_count: Option<usize>,
    pub(crate) gbm_surface_has_free_buffers: Option<bool>,
}

impl NativeScanoutKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::AtomicEglGbmExplicit => "explicit Atomic EGL/GLES GBM",
            Self::NativeEglGbmOpaqueCompatibility => "opaque EGL/GLES GBM compatibility",
            Self::GbmCpuWritePageFlip => "GBM CPU-write pageflip",
            Self::DumbFramebuffer => "KMS dumb framebuffer",
            Self::Unavailable => "unavailable",
        }
    }

    pub(crate) const fn metric_name(self) -> &'static str {
        match self {
            Self::AtomicEglGbmExplicit => "atomic-egl-gbm-explicit",
            Self::NativeEglGbmOpaqueCompatibility => "native-egl-gbm-opaque",
            Self::GbmCpuWritePageFlip => "gbm-cpu-write-pageflip",
            Self::DumbFramebuffer => "dumb-framebuffer",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativePaintStats {
    pub(crate) backend: NativeScanoutKind,
    pub(crate) scanout_format: Option<u32>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bytes: usize,
    pub(crate) copy_bytes: usize,
    pub(crate) write_bytes: usize,
    pub(crate) gpu_draw_us: u64,
    pub(crate) egl_swap_us: u64,
    pub(crate) shm_upload_bytes: usize,
    pub(crate) dmabuf_imports: usize,
    pub(crate) dmabuf_reuses: usize,
    pub(crate) dmabuf_import_failures: usize,
    pub(crate) dmabuf_cache_entries: usize,
    pub(crate) dmabuf_cache_peak_entries: usize,
    pub(crate) dmabuf_cache_evictions: usize,
    pub(crate) dmabuf_current_resource_reuses: usize,
    pub(crate) dmabuf_cache_hits: usize,
    pub(crate) dmabuf_cache_misses: usize,
    pub(crate) dmabuf_cache_insertions: usize,
    pub(crate) dmabuf_cache_evictions_dead: usize,
    pub(crate) dmabuf_cache_evictions_surface_bound: usize,
    pub(crate) dmabuf_cache_evictions_surface_destroyed: usize,
    pub(crate) dmabuf_cache_max_entries_for_one_surface: usize,
    pub(crate) surface_resource_candidates: usize,
    pub(crate) surface_resource_consumers: usize,
    pub(crate) surface_resource_deferred: usize,
    pub(crate) shm_full_resyncs: usize,
    pub(crate) scene_rebuild: DesktopSceneRebuildKind,
    pub(crate) frame_copy: DesktopFrameCopyKind,
    pub(crate) total_us: u64,
    pub(crate) render_us: u64,
    pub(crate) copy_us: u64,
    pub(crate) write_us: u64,
    pub(crate) gles_repaint: Option<GlesSceneFrameStats>,
    pub(crate) swap_with_damage_used: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NativePaintOutcome {
    Skipped(NativePaintStats),
    Rendered {
        stats: NativePaintStats,
        lifecycle: LifecycleFrameSnapshot,
    },
    LifecycleFallback {
        stats: NativePaintStats,
        fallbacks: LifecycleRenderFallbacks,
    },
}

impl NativePaintOutcome {
    pub(crate) const fn stats(&self) -> NativePaintStats {
        match self {
            Self::Skipped(stats)
            | Self::Rendered { stats, .. }
            | Self::LifecycleFallback { stats, .. } => *stats,
        }
    }

    pub(crate) fn require_rendered(self, context: &str) -> io::Result<NativePaintStats> {
        match self {
            Self::Rendered { stats, .. } => Ok(stats),
            Self::Skipped(_) => Err(io::Error::other(format!(
                "{context} unexpectedly produced no rendered frame"
            ))),
            Self::LifecycleFallback { .. } => Err(io::Error::other(format!(
                "{context} requested a recoverable lifecycle fallback"
            ))),
        }
    }
}

impl NativePaintStats {
    pub(crate) fn fields(self) -> Vec<NativePerfField> {
        let mut fields = vec![
            NativePerfField::str("backend", self.backend.metric_name()),
            NativePerfField::str("scanout", self.backend.as_str()),
            NativePerfField::u64("width", u64::from(self.width)),
            NativePerfField::u64("height", u64::from(self.height)),
            NativePerfField::usize("bytes", self.bytes),
            NativePerfField::usize("copy_bytes", self.copy_bytes),
            NativePerfField::usize("full_frame_cpu_copy_bytes", self.copy_bytes),
            NativePerfField::usize("write_bytes", self.write_bytes),
            NativePerfField::u64("gpu_draw_us", self.gpu_draw_us),
            NativePerfField::u64("egl_swap_us", self.egl_swap_us),
            NativePerfField::usize("shm_upload_bytes", self.shm_upload_bytes),
            NativePerfField::usize("dmabuf_imports", self.dmabuf_imports),
            NativePerfField::usize("dmabuf_reuses", self.dmabuf_reuses),
            NativePerfField::usize("dmabuf_import_failures", self.dmabuf_import_failures),
            NativePerfField::usize("dmabuf_cache_entries", self.dmabuf_cache_entries),
            NativePerfField::usize("dmabuf_cache_peak_entries", self.dmabuf_cache_peak_entries),
            NativePerfField::usize("dmabuf_cache_evictions", self.dmabuf_cache_evictions),
            NativePerfField::usize(
                "dmabuf_current_resource_reuses",
                self.dmabuf_current_resource_reuses,
            ),
            NativePerfField::usize("dmabuf_cache_hits", self.dmabuf_cache_hits),
            NativePerfField::usize("dmabuf_cache_misses", self.dmabuf_cache_misses),
            NativePerfField::usize("dmabuf_cache_insertions", self.dmabuf_cache_insertions),
            NativePerfField::usize(
                "dmabuf_cache_evictions_dead",
                self.dmabuf_cache_evictions_dead,
            ),
            NativePerfField::usize(
                "dmabuf_cache_evictions_surface_bound",
                self.dmabuf_cache_evictions_surface_bound,
            ),
            NativePerfField::usize(
                "dmabuf_cache_evictions_surface_destroyed",
                self.dmabuf_cache_evictions_surface_destroyed,
            ),
            NativePerfField::usize(
                "dmabuf_cache_max_entries_for_one_surface",
                self.dmabuf_cache_max_entries_for_one_surface,
            ),
            NativePerfField::usize(
                "surface_resource_candidates",
                self.surface_resource_candidates,
            ),
            NativePerfField::usize(
                "surface_resource_consumers",
                self.surface_resource_consumers,
            ),
            NativePerfField::usize("surface_resource_deferred", self.surface_resource_deferred),
            NativePerfField::usize("shm_full_resyncs", self.shm_full_resyncs),
            NativePerfField::str("scene_rebuild", self.scene_rebuild.as_str()),
            NativePerfField::str("frame_copy", self.frame_copy.as_str()),
            NativePerfField::u64("paint_us", self.total_us),
            NativePerfField::u64("render_us", self.render_us),
            NativePerfField::u64("copy_us", self.copy_us),
            NativePerfField::u64("write_us", self.write_us),
        ];
        if self.backend == NativeScanoutKind::AtomicEglGbmExplicit {
            fields.extend([
                NativePerfField::u64(
                    "output_slot_linear_payload_bytes",
                    output_slot_linear_payload_bytes(self.width, self.height),
                ),
                NativePerfField::u64(
                    "output_pool_linear_payload_bytes",
                    output_pool_linear_payload_bytes(self.width, self.height),
                ),
                NativePerfField::u64(
                    "incremental_third_slot_linear_payload_bytes",
                    incremental_third_slot_linear_payload_bytes(self.width, self.height),
                ),
            ]);
        }
        if let Some(scanout_format) = self.scanout_format {
            fields.push(NativePerfField::str(
                "scanout_format",
                native_visual_label(scanout_format),
            ));
        }
        if let Some(repaint) = self.gles_repaint {
            let output_pixels = u64::from(self.width).saturating_mul(u64::from(self.height));
            let rendered = repaint.repaint_mode != crate::egl_renderer::RepaintMode::Skip;
            fields.extend([
                NativePerfField::str("frame_decision", repaint.repaint_mode.as_str()),
                NativePerfField::str(
                    "logical_damage",
                    if repaint.current_damage_pixels == 0 {
                        "empty"
                    } else if repaint.current_damage_pixels >= output_pixels {
                        "full"
                    } else {
                        "rects"
                    },
                ),
                NativePerfField::str("repaint_mode", repaint.repaint_mode.as_str()),
                NativePerfField::str(
                    "partial_repaint_complexity_policy",
                    repaint.partial_repaint_complexity_policy.as_str(),
                ),
                NativePerfField::str(
                    "partial_repaint_complexity_action",
                    repaint.partial_repaint_complexity_action.as_str(),
                ),
                NativePerfField::usize("current_damage_rects", repaint.current_damage_rects),
                NativePerfField::u64("current_damage_pixels", repaint.current_damage_pixels),
                NativePerfField::usize("repair_damage_rects", repaint.repair_damage_rects),
                NativePerfField::u64("repair_damage_pixels", repaint.repair_damage_pixels),
                NativePerfField::bool("repaint_feedback_active", repaint.repaint_feedback_active),
                NativePerfField::u64(
                    "repaint_feedback_scissor_pixels",
                    repaint.repaint_feedback_scissor_pixels,
                ),
                NativePerfField::u64(
                    "repaint_feedback_matched_samples",
                    u64::from(repaint.repaint_feedback_matched_samples),
                ),
                NativePerfField::u64(
                    "repaint_feedback_last_gpu_ns",
                    repaint.repaint_feedback_last_gpu_ns,
                ),
                NativePerfField::usize("scissor_passes", repaint.scissor_passes),
                NativePerfField::usize("planner_passes", repaint.planner_passes),
                NativePerfField::usize(
                    "planner_commands_visited",
                    repaint.planner_commands_visited,
                ),
                NativePerfField::usize(
                    "draw_command_surface_cache_hits",
                    repaint.draw_command_surface_cache_hits,
                ),
                NativePerfField::usize(
                    "draw_command_surface_cache_misses",
                    repaint.draw_command_surface_cache_misses,
                ),
                NativePerfField::usize(
                    "draw_command_surface_cache_bypasses",
                    repaint.draw_command_surface_cache_bypasses,
                ),
                NativePerfField::usize(
                    "draw_command_surface_cache_suspended",
                    repaint.draw_command_surface_cache_suspended,
                ),
                NativePerfField::usize(
                    "blur_dependency_cache_hits",
                    repaint.blur_dependency_cache_hits,
                ),
                NativePerfField::usize(
                    "blur_dependency_cache_misses",
                    repaint.blur_dependency_cache_misses,
                ),
                NativePerfField::usize(
                    "blur_dependency_cache_bypasses",
                    repaint.blur_dependency_cache_bypasses,
                ),
                NativePerfField::usize(
                    "blur_dependency_cache_admissions",
                    repaint.blur_dependency_cache_admissions,
                ),
                NativePerfField::usize(
                    "checkpoint_snapshot_builds",
                    repaint.checkpoint_snapshot_builds,
                ),
                NativePerfField::usize(
                    "checkpoint_snapshot_bypasses",
                    repaint.checkpoint_snapshot_bypasses,
                ),
                NativePerfField::usize(
                    "checkpoint_arena_reused_commands",
                    repaint.checkpoint_arena_reused_commands,
                ),
                NativePerfField::usize(
                    "checkpoint_arena_reserved_bytes",
                    repaint.checkpoint_arena_reserved_bytes,
                ),
                NativePerfField::usize("base_region_plan_builds", repaint.base_region_plan_builds),
                NativePerfField::usize("base_region_cache_hits", repaint.base_region_cache_hits),
                NativePerfField::usize(
                    "base_region_cache_saved_pairs",
                    repaint.base_region_cache_saved_pairs,
                ),
                NativePerfField::usize(
                    "base_region_incremental_reused_repairs",
                    repaint.base_region_incremental_reused_repairs,
                ),
                NativePerfField::usize(
                    "base_region_spatial_queries",
                    repaint.base_region_spatial_queries,
                ),
                NativePerfField::usize(
                    "base_region_spatial_index_builds",
                    repaint.base_region_spatial_index_builds,
                ),
                NativePerfField::usize(
                    "base_region_spatial_skipped_commands",
                    repaint.base_region_spatial_skipped_commands,
                ),
                NativePerfField::usize(
                    "base_region_spatial_skipped_pairs",
                    repaint.base_region_spatial_skipped_pairs,
                ),
                NativePerfField::usize("base_region_input_rects", repaint.base_region_input_rects),
                NativePerfField::usize(
                    "base_region_normalized_rects",
                    repaint.base_region_normalized_rects,
                ),
                NativePerfField::usize(
                    "base_region_commands_visited",
                    repaint.base_region_commands_visited,
                ),
                NativePerfField::usize(
                    "base_region_command_repair_tests",
                    repaint.base_region_command_repair_tests,
                ),
                NativePerfField::usize(
                    "base_region_planned_commands",
                    repaint.base_region_planned_commands,
                ),
                NativePerfField::usize("base_region_clip_pieces", repaint.base_region_clip_pieces),
                NativePerfField::usize(
                    "base_region_texture_binds",
                    repaint.base_region_texture_binds,
                ),
                NativePerfField::usize("base_region_draw_calls", repaint.base_region_draw_calls),
                NativePerfField::usize(
                    "base_region_occlusion_overflow_fallbacks",
                    repaint.base_region_occlusion_overflow_fallbacks,
                ),
                NativePerfField::usize(
                    "base_region_legacy_fallbacks",
                    repaint.base_region_legacy_fallbacks,
                ),
                NativePerfField::usize(
                    "base_region_legacy_mode_frames",
                    repaint.base_region_legacy_mode_frames,
                ),
                NativePerfField::usize(
                    "legacy_scene_scan_pairs_baseline",
                    repaint.legacy_scene_scan_pairs_baseline,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_plan_builds",
                    repaint.effect_scene_replay_plan_builds,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_input_rects",
                    repaint.effect_scene_replay_input_rects,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_normalized_rects",
                    repaint.effect_scene_replay_normalized_rects,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_commands_visited",
                    repaint.effect_scene_replay_commands_visited,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_command_region_tests",
                    repaint.effect_scene_replay_command_region_tests,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_planned_commands",
                    repaint.effect_scene_replay_planned_commands,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_clip_pieces",
                    repaint.effect_scene_replay_clip_pieces,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_texture_binds",
                    repaint.effect_scene_replay_texture_binds,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_draw_calls",
                    repaint.effect_scene_replay_draw_calls,
                ),
                NativePerfField::usize(
                    "effect_scene_replay_legacy_fallbacks",
                    repaint.effect_scene_replay_legacy_fallbacks,
                ),
                NativePerfField::usize(
                    "replay_capture_region_plan_builds",
                    repaint.replay_capture_region_plan_builds,
                ),
                NativePerfField::usize(
                    "replay_capture_region_input_rects",
                    repaint.replay_capture_region_input_rects,
                ),
                NativePerfField::usize(
                    "replay_capture_region_normalized_rects",
                    repaint.replay_capture_region_normalized_rects,
                ),
                NativePerfField::usize(
                    "replay_capture_actual_scene_commands_visited",
                    repaint.replay_capture_actual_scene_commands_visited,
                ),
                NativePerfField::usize(
                    "replay_capture_actual_command_region_tests",
                    repaint.replay_capture_actual_command_region_tests,
                ),
                NativePerfField::usize(
                    "replay_capture_actual_planned_commands",
                    repaint.replay_capture_actual_planned_commands,
                ),
                NativePerfField::usize(
                    "replay_capture_actual_clip_pieces",
                    repaint.replay_capture_actual_clip_pieces,
                ),
                NativePerfField::usize(
                    "replay_capture_actual_texture_binds",
                    repaint.replay_capture_actual_texture_binds,
                ),
                NativePerfField::usize(
                    "replay_capture_actual_draw_calls",
                    repaint.replay_capture_actual_draw_calls,
                ),
                NativePerfField::usize(
                    "replay_capture_region_legacy_fallbacks",
                    repaint.replay_capture_region_legacy_fallbacks,
                ),
                NativePerfField::usize("commands_drawable", repaint.commands_drawable),
                NativePerfField::usize("draw_command_replays", repaint.draw_command_replays),
                NativePerfField::usize("commands_considered", repaint.commands_considered),
                NativePerfField::usize("commands_executed", repaint.commands_executed),
                NativePerfField::usize(
                    "missing_required_decoration_resources",
                    repaint.missing_required_decoration_resources,
                ),
                NativePerfField::usize(
                    "commands_rejected_outside_damage",
                    repaint.commands_rejected_outside_damage,
                ),
                NativePerfField::usize(
                    "commands_rejected_outside_remaining",
                    repaint.commands_rejected_outside_remaining,
                ),
                NativePerfField::usize(
                    "commands_rejected_occluded",
                    repaint.commands_rejected_occluded,
                ),
                NativePerfField::usize(
                    "opaque_rectangles_subtracted",
                    repaint.opaque_rectangles_subtracted,
                ),
                NativePerfField::usize(
                    "planner_early_terminations",
                    repaint.planner_early_terminations,
                ),
                NativePerfField::usize(
                    "region_fragmentation_overflow_fallbacks",
                    repaint.region_fragmentation_overflow_fallbacks,
                ),
                NativePerfField::usize(
                    "scene_replay_work_overflow_fallbacks",
                    repaint.scene_replay_work_overflow_fallbacks,
                ),
                NativePerfField::usize("peak_region_piece_count", repaint.peak_region_piece_count),
                NativePerfField::usize("texture_binds", repaint.texture_binds),
                NativePerfField::usize("draw_calls", repaint.draw_calls),
                NativePerfField::usize("scene_vbo_uploads", repaint.scene_vbo_uploads),
                NativePerfField::usize("scene_vbo_upload_bytes", repaint.scene_vbo_upload_bytes),
                NativePerfField::usize("overlay_vbo_uploads", repaint.overlay_vbo_uploads),
                NativePerfField::usize(
                    "overlay_vbo_upload_bytes",
                    repaint.overlay_vbo_upload_bytes,
                ),
                NativePerfField::usize("damage_history_depth", repaint.history_depth),
                NativePerfField::u64(
                    "output_pixels_avoided",
                    output_pixels.saturating_sub(repaint.repair_damage_pixels),
                ),
                NativePerfField::bool("swap_with_damage", self.swap_with_damage_used),
                NativePerfField::bool("partial_repaint_enabled", repaint.partial_repaint_enabled),
                NativePerfField::bool(
                    "contradictory_empty_damage",
                    repaint.contradictory_empty_damage,
                ),
                NativePerfField::bool("scene_snapshot_committed", rendered),
                NativePerfField::bool("egl_swap_attempted", rendered),
                NativePerfField::bool("egl_swap_succeeded", rendered),
                NativePerfField::bool("gbm_front_buffer_locked", rendered),
                NativePerfField::bool("ready_frame_created", rendered),
                NativePerfField::usize(
                    "effect_instances_visible",
                    repaint.effect_instances_visible,
                ),
                NativePerfField::usize("effect_instances_pruned", repaint.effect_instances_pruned),
                NativePerfField::usize(
                    "effect_instances_executed",
                    repaint.effect_instances_executed,
                ),
                NativePerfField::usize("effect_instances_failed", repaint.effect_instances_failed),
                NativePerfField::usize("render_graph_passes", repaint.render_graph_passes),
                NativePerfField::usize("effect_passes_executed", repaint.effect_passes_executed),
                NativePerfField::usize(
                    "render_graph_peak_live_textures",
                    repaint.render_graph_peak_live_textures,
                ),
                NativePerfField::u64(
                    "effect_graph_peak_live_bytes",
                    repaint.effect_graph_peak_live_bytes,
                ),
                NativePerfField::u64("effect_capture_pixels", repaint.effect_capture_pixels),
                NativePerfField::u64(
                    "effect_capture_pixels_executed",
                    repaint.effect_capture_pixels_executed,
                ),
                NativePerfField::u64("effect_output_pixels", repaint.effect_output_pixels),
                NativePerfField::usize("blur_downsample_passes", repaint.blur_downsample_passes),
                NativePerfField::usize("blur_upsample_passes", repaint.blur_upsample_passes),
                NativePerfField::usize(
                    "effect_resource_allocations",
                    repaint.effect_resource_allocations,
                ),
                NativePerfField::usize(
                    "effect_resource_acquisitions",
                    repaint.effect_resource_acquisitions,
                ),
                NativePerfField::usize("effect_resource_reuses", repaint.effect_resource_reuses),
                NativePerfField::usize(
                    "effect_resource_evictions",
                    repaint.effect_resource_evictions,
                ),
                NativePerfField::usize(
                    "effect_resource_allocations_total",
                    repaint.effect_resource_allocations_total,
                ),
                NativePerfField::usize(
                    "effect_resource_reuses_total",
                    repaint.effect_resource_reuses_total,
                ),
                NativePerfField::usize(
                    "effect_resource_evictions_total",
                    repaint.effect_resource_evictions_total,
                ),
                NativePerfField::u64("effect_gpu_cache_bytes", repaint.effect_gpu_cache_bytes),
                NativePerfField::u64(
                    "effect_gpu_cache_peak_bytes",
                    repaint.effect_gpu_cache_peak_bytes,
                ),
                NativePerfField::u64("effect_gpu_budget_bytes", repaint.effect_gpu_budget_bytes),
                NativePerfField::usize("effect_gpu_cached_keys", repaint.effect_gpu_cached_keys),
                NativePerfField::usize(
                    "effect_gpu_cached_textures",
                    repaint.effect_gpu_cached_textures,
                ),
                NativePerfField::usize(
                    "effect_gpu_checked_out_textures",
                    repaint.effect_gpu_checked_out_textures,
                ),
                NativePerfField::usize("shader_cache_capacity", repaint.shader_cache_capacity),
                NativePerfField::usize("shader_cache_entries", repaint.shader_cache_entries),
                NativePerfField::usize(
                    "shader_cache_peak_entries",
                    repaint.shader_cache_peak_entries,
                ),
                NativePerfField::usize(
                    "shader_cache_evictions_total",
                    repaint.shader_cache_evictions_total,
                ),
            ]);
            if let Some(age) = repaint.buffer_age {
                fields.push(NativePerfField::u64("egl_buffer_age", u64::from(age)));
            }
            if let Some(reason) = repaint.fallback_reason {
                fields.push(NativePerfField::str("full_repaint_reason", reason.as_str()));
            }
            if let Some(reason) = repaint.effect_failure_reason {
                fields.push(NativePerfField::str(
                    "effect_failure_reason",
                    reason.as_str(),
                ));
            }
        }
        fields
    }
}
