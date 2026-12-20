use super::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct GpuTimingDiagnosticsRecord {
    pub(super) enabled: bool,
    pub(super) effect_graph_host_cpu_ns: u64,
    pub(super) effect_pass_host_cpu_ns: u64,
    pub(super) gpu_memory: GpuMemoryInfoSample,
    pub(super) max_host_effect_pass: Option<MaxHostEffectPassTiming>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TimingSpanMetadata {
    pub(super) scope_id: u64,
    pub(super) frame_id: Option<u64>,
    pub(super) pass_id: Option<u64>,
    pub(super) instance_id: Option<u64>,
    pub(super) purpose: TimingSpanPurpose,
    pub(super) kind: Option<oblivion_one::effects::RenderPassKind>,
    pub(super) work: PassTimingWork,
    pub(super) capture: Option<CaptureTimingMetadata>,
    pub(super) replay_execution: Option<ReplayCaptureExecutionDetail>,
    pub(super) host_timing: Option<EffectPassHostTiming>,
    pub(super) scene_replay: Option<SceneReplayTimingMetadata>,
    pub(super) scene_replay_execution: Option<SceneReplayExecutionDetail>,
    pub(super) checkpoint_command: Option<CheckpointReplayCommandTimingMetadata>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PollOutcome {
    Empty,
    NotReady,
    Ready {
        duration_ns: Option<u64>,
        record: Option<GpuTimingRecord>,
    },
    Invalid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum QueryResolution {
    Unavailable,
    Disjoint,
    Ready((u64, u64)),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TimingCategory {
    SceneCapture,
    SurfaceCapture,
    NormalizeInput,
    DualKawaseDownsample,
    DualKawaseUpsample,
    Fragment,
    Blend,
    Mask,
    Composite,
    OutputPostProcess,
}

impl TimingCategory {
    pub(super) const fn index(self) -> usize {
        match self {
            Self::SceneCapture => 0,
            Self::SurfaceCapture => 1,
            Self::NormalizeInput => 2,
            Self::DualKawaseDownsample => 3,
            Self::DualKawaseUpsample => 4,
            Self::Fragment => 5,
            Self::Blend => 6,
            Self::Mask => 7,
            Self::Composite => 8,
            Self::OutputPostProcess => 9,
        }
    }

    pub(super) fn from_render_pass_kind(kind: oblivion_one::effects::RenderPassKind) -> Self {
        match kind {
            RenderPassKind::SceneCapture => Self::SceneCapture,
            RenderPassKind::SurfaceCapture => Self::SurfaceCapture,
            RenderPassKind::NormalizeInput => Self::NormalizeInput,
            // Gaussian work reuses the blur buckets so the log schema stays
            // fixed: reductions are blur downsample time, the horizontal and
            // vertical kernels are blur upsample (resolve) time.
            RenderPassKind::DualKawaseDownsample | RenderPassKind::GaussianDownsample => {
                Self::DualKawaseDownsample
            }
            RenderPassKind::DualKawaseUpsample
            | RenderPassKind::GaussianHorizontal
            | RenderPassKind::GaussianVertical => Self::DualKawaseUpsample,
            RenderPassKind::Fragment => Self::Fragment,
            RenderPassKind::Blend => Self::Blend,
            RenderPassKind::Mask => Self::Mask,
            RenderPassKind::Composite => Self::Composite,
            RenderPassKind::OutputPostProcess => Self::OutputPostProcess,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MaxCapturePassTiming {
    pub(super) duration_ns: u64,
    pub(super) pass_id: u64,
    pub(super) instance_id: u64,
    pub(super) kind: RenderPassKind,
    pub(super) mode: CaptureTimingMode,
    pub(super) effect_pixels: u64,
    pub(super) checkpoint_count: usize,
    pub(super) replay_execution: Option<ReplayCaptureExecutionDetail>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MaxEffectPassTiming {
    pub(super) duration_ns: u64,
    pub(super) pass_id: u64,
    pub(super) instance_id: u64,
    pub(super) kind: RenderPassKind,
    pub(super) effect_pixels: u64,
    pub(super) damage_rect_count: usize,
    pub(super) damage_bbox_pixels: u64,
    pub(super) target_width: u32,
    pub(super) target_height: u32,
    pub(super) capture_mode: Option<CaptureTimingMode>,
    pub(super) host_timing: Option<EffectPassHostTiming>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MaxHostEffectPassTiming {
    pub(super) total_host_ns: u64,
    pub(super) pass_id: u64,
    pub(super) instance_id: u64,
    pub(super) kind: RenderPassKind,
    pub(super) gpu_duration_ns: u64,
    pub(super) execute_host_ns: u64,
    pub(super) begin_query_submit_host_ns: u64,
    pub(super) end_query_submit_host_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MaxSceneReplayTiming {
    pub(super) duration_ns: u64,
    pub(super) owner_pass_id: u64,
    pub(super) owner_instance_id: u64,
    pub(super) kind: RenderPassKind,
    pub(super) checkpoint_count: usize,
    pub(super) command_start: usize,
    pub(super) command_end: usize,
    pub(super) command_count: usize,
    pub(super) scene_commands_total: usize,
    pub(super) active_work_rects: usize,
    pub(super) active_work_pixels: u64,
    pub(super) command_region_pairs: usize,
    pub(super) scene_scan_pairs: usize,
    pub(super) pending_checkpoint_requirements: usize,
    pub(super) host_cpu_ns: u64,
    pub(super) commands_considered: usize,
    pub(super) commands_executed: usize,
    pub(super) draw_calls: usize,
    pub(super) texture_binds: usize,
    pub(super) scene_vbo_uploads: usize,
    pub(super) scene_vbo_upload_bytes: usize,
}

type MaxCompositeSceneReplayTiming = MaxSceneReplayTiming;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TimedPassBoundary {
    pub(super) pass_id: u64,
    pub(super) instance_id: u64,
    pub(super) kind: RenderPassKind,
    pub(super) capture_mode: Option<CaptureTimingMode>,
    pub(super) checkpoint_count: usize,
}

impl TimedPassBoundary {
    pub(super) fn from_metadata(
        metadata: TimingSpanMetadata,
        kind: RenderPassKind,
    ) -> Option<Self> {
        let (Some(pass_id), Some(instance_id)) = (metadata.pass_id, metadata.instance_id) else {
            return None;
        };
        let capture = matches!(
            kind,
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
        )
        .then_some(metadata.capture)
        .flatten();
        Some(Self {
            pass_id,
            instance_id,
            kind,
            capture_mode: capture.map(|capture| capture.mode),
            checkpoint_count: capture.map_or(0, |capture| capture.checkpoint_count),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TimedPassEndpoint {
    pub(super) timestamp_ns: u64,
    pub(super) boundary: TimedPassBoundary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GraphGapPosition {
    None,
    Pre,
    Inter,
    Post,
}

impl GraphGapPosition {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pre => "pre",
            Self::Inter => "inter",
            Self::Post => "post",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct GraphGapTiming {
    pub(super) duration_ns: u64,
    pub(super) position: GraphGapPosition,
    pub(super) after: Option<TimedPassBoundary>,
    pub(super) before: Option<TimedPassBoundary>,
}

impl GraphGapTiming {
    pub(super) const fn unavailable() -> Self {
        Self {
            duration_ns: 0,
            position: GraphGapPosition::None,
            after: None,
            before: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct GpuTimingRecord {
    pub(super) cost_report: Option<CostReport>,
    pub(super) frame_id: Option<u64>,
    pub(super) scope_id: u64,
    pub(super) scope_role: TimingScopeRole,
    pub(super) total_ns: u64,
    pub(super) durations_ns: [u64; 10],
    pub(super) pixels: [u64; 10],
    pub(super) timed_passes: usize,
    pub(super) dropped_passes: usize,
    pub(super) query_pool_capacity: usize,
    pub(super) query_pool_high_water: usize,
    pub(super) dropped_spans: usize,
    pub(super) disjoint_invalidated_spans: usize,
    pub(super) scene_capture_ns: u64,
    pub(super) surface_capture_ns: u64,
    pub(super) replay_capture_ns: u64,
    pub(super) framebuffer_capture_ns: u64,
    pub(super) framebuffer_blit_capture_ns: u64,
    pub(super) framebuffer_shader_copy_capture_ns: u64,
    pub(super) checkpoint_capture_ns: u64,
    pub(super) scene_capture_passes: usize,
    pub(super) surface_capture_passes: usize,
    pub(super) replay_capture_passes: usize,
    pub(super) framebuffer_capture_passes: usize,
    pub(super) framebuffer_blit_capture_passes: usize,
    pub(super) framebuffer_shader_copy_capture_passes: usize,
    pub(super) checkpoint_capture_passes: usize,
    pub(super) scene_capture_pixels: u64,
    pub(super) surface_capture_pixels: u64,
    pub(super) replay_capture_pixels: u64,
    pub(super) framebuffer_capture_pixels: u64,
    pub(super) framebuffer_blit_capture_pixels: u64,
    pub(super) framebuffer_shader_copy_capture_pixels: u64,
    pub(super) checkpoint_capture_pixels: u64,
    pub(super) capture_execution_pixels: u64,
    pub(super) scene_capture_execution_pixels: u64,
    pub(super) surface_capture_execution_pixels: u64,
    pub(super) replay_capture_execution_pixels: u64,
    pub(super) framebuffer_capture_execution_pixels: u64,
    pub(super) framebuffer_shader_copy_capture_execution_pixels: u64,
    pub(super) checkpoint_capture_execution_pixels: u64,
    pub(super) replay_capture_execution_passes: usize,
    pub(super) framebuffer_capture_execution_passes: usize,
    pub(super) checkpoint_capture_execution_passes: usize,
    pub(super) replay_capture_commands: usize,
    pub(super) checkpoint_dependency_edges: usize,
    pub(super) replay_capture_materialization_rects: usize,
    pub(super) replay_capture_execution_regions: usize,
    pub(super) replay_capture_disjoint_overflows: usize,
    pub(super) replay_capture_command_region_pairs: usize,
    pub(super) replay_capture_scene_scan_pairs: usize,
    pub(super) replay_capture_planner_commands_visited: usize,
    pub(super) replay_capture_planner_commands_drawable: usize,
    pub(super) replay_capture_commands_executed: usize,
    pub(super) replay_capture_draw_calls: usize,
    pub(super) replay_capture_host_cpu_ns: u64,
    pub(super) replay_capture_selection_cpu_ns: u64,
    pub(super) replay_capture_visibility_cpu_ns: u64,
    pub(super) replay_capture_draw_submit_cpu_ns: u64,
    pub(super) composite_scene_replay_timing_available: bool,
    pub(super) composite_scene_replay_expected_spans: usize,
    pub(super) composite_scene_replay_resolved_spans: usize,
    pub(super) composite_scene_replay_gpu_ns: u64,
    pub(super) composite_scene_replay_host_cpu_ns: u64,
    pub(super) composite_scene_replay_scene_scan_pairs: usize,
    pub(super) composite_scene_replay_commands_executed: usize,
    pub(super) composite_scene_replay_draw_calls: usize,
    pub(super) composite_scene_replay_texture_binds: usize,
    pub(super) checkpoint_scene_replay_timing_available: bool,
    pub(super) checkpoint_scene_replay_expected_spans: usize,
    pub(super) checkpoint_scene_replay_resolved_spans: usize,
    pub(super) checkpoint_scene_replay_gpu_ns: u64,
    pub(super) checkpoint_scene_replay_host_cpu_ns: u64,
    pub(super) checkpoint_scene_replay_scene_scan_pairs: usize,
    pub(super) checkpoint_scene_replay_commands_executed: usize,
    pub(super) checkpoint_scene_replay_draw_calls: usize,
    pub(super) checkpoint_scene_replay_texture_binds: usize,
    pub(super) checkpoint_replay_command_timing_enabled: bool,
    pub(super) checkpoint_replay_command_timing_available: bool,
    pub(super) checkpoint_replay_command_budget_limit: usize,
    pub(super) checkpoint_replay_command_budget_reserved: usize,
    pub(super) checkpoint_replay_command_budget_exhausted: bool,
    pub(super) checkpoint_replay_command_expected_spans: usize,
    pub(super) checkpoint_replay_command_resolved_spans: usize,
    pub(super) checkpoint_replay_command_gpu_ns: u64,
    pub(super) checkpoint_replay_command_host_cpu_ns: u64,
    pub(super) checkpoint_replay_command_residual_available: bool,
    pub(super) checkpoint_replay_command_residual_ns: u64,
    pub(super) max_checkpoint_replay_command: Option<MaxCheckpointReplayCommandTiming>,
    pub(super) graph_residual_attribution_available: bool,
    pub(super) scene_replay_attributed_ns: u64,
    pub(super) graph_residual_unattributed_ns: u64,
    pub(super) capture_execution_summary_available: bool,
    pub(super) checkpoint_cache_hits: usize,
    pub(super) checkpoint_cache_full_refreshes: usize,
    pub(super) checkpoint_cache_zero_copy_hits: usize,
    pub(super) checkpoint_cache_update_pixels: u64,
    pub(super) checkpoint_cache_domain_pixels: u64,
    pub(super) checkpoint_cache_saved_pixels: u64,
    pub(super) replay_capture_cache_hits: usize,
    pub(super) replay_capture_cache_full_refreshes: usize,
    pub(super) replay_capture_cache_zero_copy_hits: usize,
    pub(super) replay_capture_cache_update_pixels: u64,
    pub(super) replay_capture_cache_domain_pixels: u64,
    pub(super) replay_capture_cache_saved_pixels: u64,
    pub(super) checkpoint_causal_proven_unchanged: usize,
    pub(super) checkpoint_causal_unproven: usize,
    pub(super) checkpoint_causal_dependency_changed: usize,
    pub(super) checkpoint_causal_scene_prefix_changed: usize,
    pub(super) checkpoint_cache_entries: usize,
    pub(super) checkpoint_cache_bytes: u64,
    pub(super) checkpoint_cache_admission: CheckpointCacheAdmissionStats,
    pub(super) capture_downsample_fusion_candidates: usize,
    pub(super) capture_downsample_fusion_executed: usize,
    pub(super) capture_downsample_fusion_elided_capture_pixels: u64,
    pub(super) capture_downsample_fusion_output_pixels: u64,
    pub(super) capture_downsample_fusion_ineligible: usize,
    pub(super) max_capture_pass: Option<MaxCapturePassTiming>,
    pub(super) max_effect_pass: Option<MaxEffectPassTiming>,
    pub(super) max_composite_scene_replay: Option<MaxCompositeSceneReplayTiming>,
    pub(super) max_checkpoint_scene_replay: Option<MaxSceneReplayTiming>,
    pub(super) diagnostics: GpuTimingDiagnosticsRecord,
    pub(super) graph_gap_attribution_available: bool,
    pub(super) max_graph_gap: GraphGapTiming,
}

impl GpuTimingRecord {
    pub(super) fn capture_ns(&self) -> u64 {
        self.durations_ns[TimingCategory::SceneCapture.index()]
            .saturating_add(self.durations_ns[TimingCategory::SurfaceCapture.index()])
    }

    pub(super) fn pass_timed_ns(&self) -> u64 {
        self.durations_ns
            .iter()
            .copied()
            .fold(0, u64::saturating_add)
    }

    pub(super) fn graph_unattributed_ns(&self) -> u64 {
        self.total_ns.saturating_sub(self.pass_timed_ns())
    }
}
