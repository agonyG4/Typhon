use oblivion_one::{
    compositor::{self, DecorationRenderInstance, RenderableSurface, SurfaceResourceSyncState},
    window_lifecycle_animation::{
        LifecycleRenderEvidence, LifecycleRenderFallbacks, LifecycleSceneSample,
    },
};

use crate::gpu_residency::GpuResidencyRendererSummary;

use super::super::{
    EglSceneCacheKey, OutputFramebufferOrigin,
    damage::{
        BufferAge, EglPresentedDamageState, FullRepaintReason, OutputDamage,
        PartialRepaintComplexityAction, PartialRepaintComplexityPolicy, RepaintMode, RepaintPlan,
    },
    effects::EffectFailureReason,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GlesSceneFrameStats {
    pub native_static_background: bool,
    pub scene_rebuilt: bool,
    pub draw_command_surface_cache_hits: usize,
    pub draw_command_surface_cache_misses: usize,
    pub draw_command_surface_cache_bypasses: usize,
    pub draw_command_surface_cache_suspended: usize,
    pub blur_dependency_cache_hits: usize,
    pub blur_dependency_cache_misses: usize,
    pub blur_dependency_cache_bypasses: usize,
    pub blur_dependency_cache_admissions: usize,
    pub checkpoint_snapshot_builds: usize,
    pub checkpoint_snapshot_bypasses: usize,
    pub checkpoint_arena_reused_commands: usize,
    pub checkpoint_arena_reserved_bytes: usize,
    pub surface_resource_candidates: usize,
    pub surface_resource_consumers: usize,
    pub surface_resource_deferred: usize,
    pub shm_upload_bytes: usize,
    pub dmabuf_imports: usize,
    pub dmabuf_reuses: usize,
    pub dmabuf_import_failures: usize,
    /// Deprecated counters for the removed renderer surface cache. Kept at zero.
    pub dmabuf_cache_entries: usize,
    pub dmabuf_cache_peak_entries: usize,
    pub dmabuf_cache_evictions: usize,
    pub dmabuf_current_resource_reuses: usize,
    pub dmabuf_cache_hits: usize,
    pub dmabuf_cache_misses: usize,
    pub dmabuf_cache_insertions: usize,
    pub dmabuf_cache_evictions_dead: usize,
    pub dmabuf_cache_evictions_surface_bound: usize,
    pub dmabuf_cache_evictions_surface_destroyed: usize,
    pub dmabuf_cache_max_entries_for_one_surface: usize,
    pub dmabuf_active_surface_bindings: usize,
    pub dmabuf_registry_entries: usize,
    pub dmabuf_registry_known_logical_bytes: u64,
    pub dmabuf_registry_hits: usize,
    pub dmabuf_registry_misses: usize,
    pub dmabuf_registry_insertions: usize,
    pub dmabuf_registry_dead_lifetime_evictions: usize,
    pub shm_full_resyncs: usize,
    pub repaint_mode: RepaintMode,
    pub partial_repaint_complexity_policy: PartialRepaintComplexityPolicy,
    pub partial_repaint_complexity_action: PartialRepaintComplexityAction,
    pub buffer_age: Option<u32>,
    pub current_damage_rects: usize,
    pub current_damage_pixels: u64,
    pub repair_damage_rects: usize,
    pub repair_damage_pixels: u64,
    pub repaint_feedback_active: bool,
    pub repaint_feedback_scissor_pixels: u64,
    pub repaint_feedback_matched_samples: u32,
    pub repaint_feedback_last_gpu_ns: u64,
    pub base_region_plan_builds: usize,
    pub base_region_cache_hits: usize,
    pub base_region_cache_saved_pairs: usize,
    pub base_region_incremental_reused_repairs: usize,
    pub base_region_spatial_queries: usize,
    pub base_region_spatial_index_builds: usize,
    pub base_region_spatial_skipped_commands: usize,
    pub base_region_spatial_skipped_pairs: usize,
    pub base_region_input_rects: usize,
    pub base_region_normalized_rects: usize,
    pub base_region_commands_visited: usize,
    pub base_region_command_repair_tests: usize,
    pub base_region_planned_commands: usize,
    pub base_region_clip_pieces: usize,
    pub base_region_texture_binds: usize,
    pub base_region_draw_calls: usize,
    pub base_region_occlusion_overflow_fallbacks: usize,
    pub base_region_legacy_fallbacks: usize,
    pub base_region_legacy_mode_frames: usize,
    pub legacy_scene_scan_pairs_baseline: usize,
    pub effect_scene_replay_plan_builds: usize,
    pub effect_scene_replay_input_rects: usize,
    pub effect_scene_replay_normalized_rects: usize,
    pub effect_scene_replay_commands_visited: usize,
    pub effect_scene_replay_command_region_tests: usize,
    pub effect_scene_replay_planned_commands: usize,
    pub effect_scene_replay_clip_pieces: usize,
    pub effect_scene_replay_texture_binds: usize,
    pub effect_scene_replay_draw_calls: usize,
    pub effect_scene_replay_legacy_fallbacks: usize,
    pub replay_capture_region_plan_builds: usize,
    pub replay_capture_region_input_rects: usize,
    pub replay_capture_region_normalized_rects: usize,
    pub replay_capture_actual_scene_commands_visited: usize,
    pub replay_capture_actual_command_region_tests: usize,
    pub replay_capture_actual_planned_commands: usize,
    pub replay_capture_actual_clip_pieces: usize,
    pub replay_capture_actual_texture_binds: usize,
    pub replay_capture_actual_draw_calls: usize,
    pub replay_capture_region_legacy_fallbacks: usize,
    pub scissor_passes: usize,
    pub planner_passes: usize,
    pub planner_commands_visited: usize,
    pub commands_drawable: usize,
    pub draw_command_replays: usize,
    pub commands_considered: usize,
    pub commands_executed: usize,
    pub missing_required_decoration_resources: usize,
    pub commands_rejected_outside_damage: usize,
    pub commands_rejected_outside_remaining: usize,
    pub commands_rejected_occluded: usize,
    pub opaque_rectangles_subtracted: usize,
    pub planner_early_terminations: usize,
    pub effect_fallbacks: usize,
    pub region_fragmentation_overflow_fallbacks: usize,
    pub scene_replay_work_overflow_fallbacks: usize,
    pub peak_region_piece_count: usize,
    pub texture_binds: usize,
    pub draw_calls: usize,
    pub scene_vbo_uploads: usize,
    pub scene_vbo_upload_bytes: usize,
    pub overlay_vbo_uploads: usize,
    pub overlay_vbo_upload_bytes: usize,
    pub history_depth: usize,
    pub fallback_reason: Option<FullRepaintReason>,
    pub partial_repaint_enabled: bool,
    pub contradictory_empty_damage: bool,
    pub orphan_decoration_count: u32,
    pub effect_instances_visible: usize,
    pub effect_instances_pruned: usize,
    pub effect_instances_executed: usize,
    pub effect_instances_failed: usize,
    pub render_graph_passes: usize,
    pub effect_passes_executed: usize,
    /// Submission-time forecast of a subset of physical effect passes.
    /// Never a whole-frame estimate, nor a render-fence measurement.
    pub effect_cost_scope_identity: Option<(u64, u64)>,
    pub effect_cost_eligible_passes: usize,
    pub effect_cost_predicted_passes: usize,
    pub effect_cost_predicted_ns: u64,
    pub render_graph_peak_live_textures: usize,
    pub effect_graph_peak_live_bytes: u64,
    pub effect_capture_pixels: u64,
    pub effect_capture_pixels_executed: u64,
    pub effect_output_pixels: u64,
    pub blur_downsample_passes: usize,
    pub blur_upsample_passes: usize,
    pub effect_resource_allocations: usize,
    pub effect_resource_acquisitions: usize,
    pub effect_resource_reuses: usize,
    pub effect_resource_evictions: usize,
    pub effect_gpu_cache_bytes: u64,
    pub effect_gpu_cache_peak_bytes: u64,
    pub effect_gpu_budget_bytes: u64,
    pub effect_gpu_cached_keys: usize,
    pub effect_gpu_cached_textures: usize,
    pub effect_gpu_checked_out_textures: usize,
    pub gpu_residency: GpuResidencyRendererSummary,
    pub effect_resource_allocations_total: usize,
    pub effect_resource_reuses_total: usize,
    pub effect_resource_evictions_total: usize,
    pub shader_cache_capacity: usize,
    pub shader_cache_entries: usize,
    pub shader_cache_peak_entries: usize,
    pub shader_cache_evictions_total: usize,
    pub effect_failure_reason: Option<EffectFailureReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameSkipReason {
    NoLogicalDamage,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EglFrameOutcome {
    Skipped {
        reason: FrameSkipReason,
        stats: GlesSceneFrameStats,
    },
    Rendered {
        commit: EglSceneFrameCommit,
        stats: GlesSceneFrameStats,
        lifecycle_evidence: LifecycleRenderEvidence,
    },
    LifecycleFallback {
        stats: GlesSceneFrameStats,
        fallbacks: LifecycleRenderFallbacks,
    },
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct EglOutputRenderTarget {
    pub(crate) framebuffer: glow::Framebuffer,
    pub(crate) sampleable_texture: Option<glow::Texture>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) buffer_age: BufferAge,
    pub(crate) framebuffer_origin: OutputFramebufferOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EglSceneFrameCommit {
    pub(in crate::egl_renderer) primary_coverage: super::super::primary_coverage::PrimaryCoverage,
    #[cfg(feature = "wallpaper-runtime")]
    pub(in crate::egl_renderer) wallpaper_revision: Option<u64>,
    #[cfg(feature = "wallpaper-runtime")]
    pub(in crate::egl_renderer) wallpaper_damage: Option<OutputDamage>,
    pub(in crate::egl_renderer) repaint_plan: RepaintPlan,
    pub(in crate::egl_renderer) damage_state: EglPresentedDamageState,
    pub(in crate::egl_renderer) scene_key: EglSceneCacheKey,
}

impl EglSceneFrameCommit {
    pub(crate) fn primary_is_complete(&self) -> bool {
        self.primary_coverage.is_complete()
    }

    pub(crate) fn primary_coverage(&self) -> &super::super::primary_coverage::PrimaryCoverage {
        &self.primary_coverage
    }

    pub(crate) const fn repaint_plan(&self) -> &RepaintPlan {
        &self.repaint_plan
    }

    #[cfg(test)]
    pub(crate) fn with_primary_coverage_for_test(
        mut self,
        coverage: super::super::primary_coverage::PrimaryCoverage,
    ) -> Self {
        self.primary_coverage = coverage;
        self
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test() -> Self {
        Self {
            primary_coverage: Default::default(),
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper_revision: None,
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper_damage: None,
            repaint_plan: RepaintPlan {
                render_damage: OutputDamage::Empty,
                repair_damage: OutputDamage::Empty,
                buffer_age: None,
                mode: RepaintMode::Skip,
                fallback_reason: None,
                ..RepaintPlan::default()
            },
            damage_state: EglPresentedDamageState::empty_for_test(),
            scene_key: EglSceneCacheKey {
                width: 1,
                height: 1,
                content_generation: 0,
                output_scale_key: 0,
                surface_signature_hash: 0,
                decoration_signature_hash: 0,
                popup_surface_signature_hash: 0,
                external_overlay_surface_signature_hash: 0,
                presentation_geometry_signature: 0,
                framebuffer_origin: OutputFramebufferOrigin::BottomLeft,
            },
        }
    }
}

/// The cursor a cursor-overlay screencopy adds to its copies of a frame whose
/// output shows the cursor on the hardware plane. It never reaches the output.
#[derive(Clone, Copy)]
pub(crate) enum CaptureCursorOverlay<'a> {
    /// The active theme or shape cursor image at this logical pointer position.
    Theme { x: i32, y: i32 },
    /// The client's cursor surface.
    Client(compositor::ClientCursorRenderState<'a>),
}

pub struct EglSceneDrawRequest<'a> {
    pub window_preview: Option<compositor::WindowPreviewImage>,
    #[cfg(feature = "wallpaper-runtime")]
    pub(crate) wallpaper_output: Option<(u64, Option<u32>, bool, u32, f32, bool)>,
    pub width: u32,
    pub height: u32,
    pub surfaces: &'a [RenderableSurface],
    pub external_overlay_surface_ids: &'a [u32],
    pub special_workspace_dim: compositor::SpecialWorkspaceDim,
    pub wallpaper_echo: Option<&'a compositor::WallpaperEcho>,
    /// Windows whose size change dissolves through a blur in this frame.
    pub resize_morphs: &'a [compositor::ResizeMorphSample],
    pub popup_surface_ids: &'a [u32],
    pub content_generation: u64,
    pub(crate) frame_id: Option<u64>,
    pub(crate) render_generation: Option<u64>,
    pub(crate) scene_generation: u64,
    pub(crate) scene_signature: u64,
    pub visual_state: compositor::DesktopVisualState,
    pub output_scale: f64,
    pub decoration_instances: &'a [DecorationRenderInstance],
    pub window_corners: &'a [oblivion_one::window_corners::WindowCornerMask],
    pub window_shadow_style: Option<oblivion_one::window_shadows::WindowShadowStyle>,
    pub effects: &'a compositor::ResolvedEffectScene,
    /// Compatibility-shaped cache input carrying the complete visual signature.
    pub presentation_visual_signature: u64,
    pub presentation_opacities:
        &'a [oblivion_one::presentation_animation::PresentationGroupOpacity],
    pub presentation_clips: &'a [oblivion_one::presentation_animation::PresentationGroupClip],
    pub presentation_owner_root_surface_ids: &'a [u32],
    pub client_cursor: Option<compositor::ClientCursorRenderState<'a>>,
    pub(crate) capture_cursor: Option<CaptureCursorOverlay<'a>>,
    pub(crate) current_damage: Option<OutputDamage>,
    pub(crate) surface_resource_sync_states: Vec<SurfaceResourceSyncState>,
    pub lifecycle: &'a LifecycleSceneSample,
    pub(crate) lifecycle_marker_insertions: &'a [(
        oblivion_one::presentation_animation::PresentationRetainedVisualIdentity,
        usize,
    )],
    pub lifecycle_surfaces: &'a [RenderableSurface],
    pub lifecycle_decorations: &'a [DecorationRenderInstance],
}
