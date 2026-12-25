use super::*;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProfilerStateKind {
    Disabled,
    Unsupported,
    Active,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SlotPhase {
    Free,
    Open,
    Pending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SpanToken {
    pub(super) slot: usize,
    pub(super) generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GraphTimingScope {
    pub(super) scope_id: u64,
    pub(super) total: SpanToken,
    pub(super) frame_id: Option<u64>,
    pub(super) host_start: Option<Instant>,
}

/// Exact, bounded completion evidence from existing graph end timestamps.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GraphCompletionHistory {
    scopes: [u64; 32],
    cursor: usize,
    latest: u64,
}
impl GraphCompletionHistory {
    pub(crate) fn contains(&self, scope: u64) -> bool {
        scope != 0 && self.scopes.contains(&scope)
    }
    pub(crate) fn latest(&self) -> u64 {
        self.latest
    }
    pub(crate) fn observe(&mut self, scope: u64) {
        if scope == 0 || self.contains(scope) {
            return;
        }
        self.scopes[self.cursor] = scope;
        self.cursor = (self.cursor + 1) % self.scopes.len();
        self.latest = self.latest.max(scope);
    }
}

impl GraphTimingScope {
    pub(crate) fn residency_scope_id(self) -> u64 {
        self.scope_id
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TimingScopeRole {
    EffectGraph,
    PrecomputedBuild,
}

impl TimingScopeRole {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::EffectGraph => "effect_graph",
            Self::PrecomputedBuild => "precomputed_build",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TimingSpanPurpose {
    Total,
    Pass,
    SceneReplay(SceneReplayTimingReason),
    CheckpointReplayCommand,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SceneReplayTimingReason {
    CompositeAdvance,
    CheckpointDependency,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CompositeSceneReplayWork {
    pub(crate) command_start: usize,
    pub(crate) command_end: usize,
    pub(crate) command_count: usize,
    pub(crate) scene_commands_total: usize,
    pub(crate) active_work_rects: usize,
    pub(crate) active_work_pixels: u64,
    pub(crate) command_region_pairs: usize,
    pub(crate) scene_scan_pairs: usize,
    pub(crate) pending_checkpoint_requirements: usize,
}

pub(crate) type SceneReplayWork = CompositeSceneReplayWork;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CompositeSceneReplayExecutionDetail {
    pub(crate) host_cpu_ns: u64,
    pub(crate) commands_considered: usize,
    pub(crate) commands_executed: usize,
    pub(crate) draw_calls: usize,
    pub(crate) texture_binds: usize,
    pub(crate) scene_vbo_uploads: usize,
    pub(crate) scene_vbo_upload_bytes: usize,
}

pub(crate) type SceneReplayExecutionDetail = CompositeSceneReplayExecutionDetail;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReplayCommandLayerIdentity {
    Surface,
    Solid,
    SolidRgba,
    DecorationAsset,
    LifecycleOverlay,
    LifecycleResolvedVisual,
    ResizeMorph,
    Cursor,
}

impl ReplayCommandLayerIdentity {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Surface => "surface",
            Self::Solid => "solid",
            Self::SolidRgba => "solid_rgba",
            Self::DecorationAsset => "decoration_asset",
            Self::LifecycleOverlay => "lifecycle_overlay",
            Self::LifecycleResolvedVisual => "lifecycle_resolved_visual",
            Self::ResizeMorph => "resize_morph",
            Self::Cursor => "cursor",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReplayCommandSampling {
    ExactNearest,
    ScaledLinear,
}

impl ReplayCommandSampling {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ExactNearest => "exact_nearest",
            Self::ScaledLinear => "scaled_linear",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReplayCommandBufferMatch {
    NotApplicable,
    Match,
    Mismatch,
}

impl ReplayCommandBufferMatch {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::NotApplicable => "not_applicable",
            Self::Match => "match",
            Self::Mismatch => "mismatch",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckpointReplayCommandTimingMetadata {
    pub(crate) owner_pass_id: u64,
    pub(crate) owner_instance_id: u64,
    pub(crate) owner_kind: RenderPassKind,
    pub(crate) checkpoint_count: usize,
    pub(crate) command_index: usize,
    pub(crate) layer: ReplayCommandLayerIdentity,
    pub(crate) layer_id: u64,
    pub(crate) sampling: ReplayCommandSampling,
    pub(crate) planned_clip_count: usize,
    pub(crate) draw_calls: usize,
    pub(crate) vertex_count: u32,
    pub(crate) surface: Option<SurfaceDrawDiagnosticIdentity>,
    pub(crate) resource: Option<ResourceSurfaceDiagnosticIdentity>,
    pub(crate) surface_resource_buffer_match: ReplayCommandBufferMatch,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct CheckpointReplayCommandHostTiming {
    pub(super) total_host_cpu_ns: u64,
    pub(super) execute_host_cpu_ns: u64,
    pub(super) begin_query_submit_host_cpu_ns: u64,
    pub(super) end_query_submit_host_cpu_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CheckpointReplayCommandGpuTimingEvent {
    pub(super) frame_id: Option<u64>,
    pub(super) scope_id: u64,
    pub(super) metadata: CheckpointReplayCommandTimingMetadata,
    pub(super) draw_calls: usize,
    pub(super) gpu_ns: u64,
    pub(super) host: CheckpointReplayCommandHostTiming,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MaxCheckpointReplayCommandTiming {
    pub(super) event: CheckpointReplayCommandGpuTimingEvent,
}

#[derive(Debug)]
pub(super) struct CheckpointReplayCommandTimingAggregate {
    pub(super) timing_available: bool,
    pub(super) budget_reserved: usize,
    pub(super) budget_exhausted: bool,
    pub(super) expected_spans: usize,
    pub(super) resolved_spans: usize,
    pub(super) gpu_ns: u64,
    pub(super) host_cpu_ns: u64,
    pub(super) max: Option<MaxCheckpointReplayCommandTiming>,
    pub(super) resolved_events: Vec<CheckpointReplayCommandGpuTimingEvent>,
}

impl CheckpointReplayCommandTimingAggregate {
    pub(super) fn enabled() -> Self {
        Self {
            timing_available: true,
            budget_reserved: 0,
            budget_exhausted: false,
            expected_spans: 0,
            resolved_spans: 0,
            gpu_ns: 0,
            host_cpu_ns: 0,
            max: None,
            resolved_events: Vec::with_capacity(
                MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE,
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckpointReplayCommandTimingSpan {
    pub(super) token: SpanToken,
    pub(super) host_start: Option<Instant>,
    pub(super) execute_host_start: Option<Instant>,
    pub(super) begin_query_submit_host_cpu_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckpointReplayCommandTimingContext {
    pub(crate) scope: GraphTimingScope,
    pub(super) parent: CheckpointSceneReplayTimingSpan,
    pub(crate) owner_pass_id: u64,
    pub(crate) owner_instance_id: u64,
    pub(crate) owner_kind: RenderPassKind,
    pub(crate) checkpoint_count: usize,
    pub(super) reserved_command_count: usize,
    pub(super) opened_command_count: usize,
}

impl CheckpointReplayCommandTimingContext {
    #[cfg(test)]
    pub(crate) const fn opened_command_count_for_test(&self) -> usize {
        self.opened_command_count
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckpointReplayCommandExecutionSpan {
    pub(crate) timing: CheckpointReplayCommandTimingSpan,
    pub(crate) metadata: CheckpointReplayCommandTimingMetadata,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SceneReplayTimingMetadata {
    pub(super) reason: SceneReplayTimingReason,
    pub(super) work: SceneReplayWork,
    pub(super) owner_kind: RenderPassKind,
    pub(super) checkpoint_count: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SceneReplayTimingAggregate {
    pub(super) timing_available: bool,
    pub(super) expected_spans: usize,
    pub(super) resolved_spans: usize,
    pub(super) gpu_ns: u64,
    pub(super) host_cpu_ns: u64,
    pub(super) scene_scan_pairs: usize,
    pub(super) commands_executed: usize,
    pub(super) draw_calls: usize,
    pub(super) texture_binds: usize,
    pub(super) max: Option<MaxSceneReplayTiming>,
}

impl Default for SceneReplayTimingAggregate {
    fn default() -> Self {
        Self {
            timing_available: true,
            expected_spans: 0,
            resolved_spans: 0,
            gpu_ns: 0,
            host_cpu_ns: 0,
            scene_scan_pairs: 0,
            commands_executed: 0,
            draw_calls: 0,
            texture_binds: 0,
            max: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureTimingMode {
    Replay,
    FramebufferBlit,
    FramebufferShaderCopy,
}

impl CaptureTimingMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Replay => "replay",
            Self::FramebufferBlit => "framebuffer_blit",
            Self::FramebufferShaderCopy => "framebuffer_shader_copy",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CaptureTimingMetadata {
    pub(crate) mode: CaptureTimingMode,
    pub(crate) checkpoint_count: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CaptureGpuTimingEvent {
    pub(super) frame_id: Option<u64>,
    pub(super) pass_id: Option<u64>,
    pub(super) instance_id: Option<u64>,
    pub(super) kind: RenderPassKind,
    pub(super) mode: CaptureTimingMode,
    pub(super) checkpoint_count: usize,
    pub(super) pixels: u64,
    pub(super) duration_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ReplayCaptureExecutionDetail {
    pub(crate) capture_cost_key: Option<CaptureCostKey>,
    pub(crate) execution_pixels: u64,
    pub(crate) materialization_rects: usize,
    pub(crate) execution_regions: usize,
    pub(crate) disjoint_overflowed: bool,

    pub(crate) candidate_commands: usize,
    pub(crate) command_region_pairs: usize,
    pub(crate) scene_commands_total: usize,
    pub(crate) scene_scan_pairs: usize,

    pub(crate) planner_commands_visited: usize,
    pub(crate) planner_commands_drawable: usize,

    pub(crate) commands_considered: usize,
    pub(crate) commands_executed: usize,
    pub(crate) draw_calls: usize,

    pub(crate) host_cpu_ns: u64,
    pub(crate) selection_cpu_ns: u64,
    pub(crate) visibility_cpu_ns: u64,
    pub(crate) draw_submit_cpu_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CaptureExecutionTimingSummary {
    pub(crate) capture_execution_pixels: u64,
    pub(crate) scene_capture_execution_pixels: u64,
    pub(crate) surface_capture_execution_pixels: u64,
    pub(crate) replay_capture_execution_pixels: u64,
    pub(crate) framebuffer_capture_execution_pixels: u64,
    pub(crate) framebuffer_shader_copy_capture_execution_pixels: u64,
    pub(crate) checkpoint_capture_execution_pixels: u64,
    pub(crate) replay_capture_passes: usize,
    pub(crate) framebuffer_capture_passes: usize,
    pub(crate) checkpoint_capture_passes: usize,
    pub(crate) replay_capture_commands: usize,
    pub(crate) checkpoint_dependency_edges: usize,
    pub(crate) replay_capture_materialization_rects: usize,
    pub(crate) replay_capture_execution_regions: usize,
    pub(crate) replay_capture_disjoint_overflows: usize,
    pub(crate) replay_capture_command_region_pairs: usize,
    pub(crate) replay_capture_scene_scan_pairs: usize,
    pub(crate) replay_capture_planner_commands_visited: usize,
    pub(crate) replay_capture_planner_commands_drawable: usize,
    pub(crate) replay_capture_commands_executed: usize,
    pub(crate) replay_capture_draw_calls: usize,
    pub(crate) replay_capture_host_cpu_ns: u64,
    pub(crate) replay_capture_selection_cpu_ns: u64,
    pub(crate) replay_capture_visibility_cpu_ns: u64,
    pub(crate) replay_capture_draw_submit_cpu_ns: u64,
    pub(crate) checkpoint_cache_hits: usize,
    pub(crate) checkpoint_cache_full_refreshes: usize,
    pub(crate) checkpoint_cache_zero_copy_hits: usize,
    pub(crate) checkpoint_cache_update_pixels: u64,
    pub(crate) checkpoint_cache_domain_pixels: u64,
    pub(crate) checkpoint_cache_saved_pixels: u64,
    pub(crate) replay_capture_cache_hits: usize,
    pub(crate) replay_capture_cache_full_refreshes: usize,
    pub(crate) replay_capture_cache_zero_copy_hits: usize,
    pub(crate) replay_capture_cache_update_pixels: u64,
    pub(crate) replay_capture_cache_domain_pixels: u64,
    pub(crate) replay_capture_cache_saved_pixels: u64,
    pub(crate) checkpoint_causal_proven_unchanged: usize,
    pub(crate) checkpoint_causal_unproven: usize,
    pub(crate) checkpoint_causal_dependency_changed: usize,
    pub(crate) checkpoint_causal_scene_prefix_changed: usize,
    pub(crate) checkpoint_cache_entries: usize,
    pub(crate) checkpoint_cache_bytes: u64,
    pub(crate) checkpoint_cache_admission: CheckpointCacheAdmissionStats,
    pub(crate) capture_downsample_fusion_candidates: usize,
    pub(crate) capture_downsample_fusion_executed: usize,
    pub(crate) capture_downsample_fusion_elided_capture_pixels: u64,
    pub(crate) capture_downsample_fusion_output_pixels: u64,
    pub(crate) capture_downsample_fusion_ineligible: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PassTimingWork {
    pub(crate) cost: Option<CostWork>,
    pub(crate) cost_prediction_ns: Option<u64>,
    pub(crate) effect_pixels: u64,
    pub(crate) damage_rect_count: usize,
    pub(crate) damage_bbox_pixels: u64,
    pub(crate) target_width: u32,
    pub(crate) target_height: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct EffectPassHostTiming {
    pub(super) total_host_ns: u64,
    pub(super) execute_host_ns: u64,
    pub(super) begin_query_submit_host_ns: u64,
    pub(super) end_query_submit_host_ns: u64,
}
