use std::{
    collections::VecDeque,
    ffi::{OsStr, c_void},
    time::Instant,
};

use glow::HasContext;
#[cfg(test)]
use oblivion_one::effects::EffectInstanceId;
use oblivion_one::effects::{MAX_EFFECT_INSTANCES_PER_OUTPUT, MAX_GRAPH_PASSES, RenderPassKind};

use super::resources::CheckpointCacheAdmissionStats;
use super::trace::EffectExecutionTrace;
use crate::egl_renderer::resources::{
    ResourceSurfaceDiagnosticIdentity, SurfaceDrawDiagnosticIdentity,
};
#[cfg(test)]
use crate::egl_renderer::resources::{
    SurfaceBufferSourceDiagnostic, SurfaceRenderBackendDiagnostic,
};

const GPU_TIMING_ENV: &str = "TYPHON_EFFECT_GPU_TIMING";
const GPU_STALL_DIAGNOSTICS_ENV: &str = "TYPHON_EFFECT_GPU_STALL_DIAGNOSTICS";
const GPU_MEMORY_INFO_EXTENSION: &str = "GL_NVX_gpu_memory_info";
const GPU_MEMORY_INFO_CURRENT_AVAILABLE_VIDMEM_NVX: u32 = 0x9049;
const GPU_MEMORY_INFO_EVICTION_COUNT_NVX: u32 = 0x904a;
const GPU_MEMORY_INFO_EVICTED_MEMORY_NVX: u32 = 0x904b;
const GPU_DISJOINT_EXT: u32 = 0x8fbb;
// Timing metadata only: zero denotes frame-shared work; ordinary effect IDs
// are non-zero EffectInstanceId values and cannot collide with it.
const FRAME_SHARED_TIMING_INSTANCE_ID: u64 = 0;
const EXPECTED_IN_FLIGHT_GRAPH_SCOPES: usize = 2;
const CURRENT_BUILTIN_BLUR_PASSES: usize = 2;
const CURRENT_PASSES_PER_BLUR_INSTANCE: usize = 1 + CURRENT_BUILTIN_BLUR_PASSES * 2 + 1;
const COMPOSITE_SCENE_REPLAY_SPANS_PER_INSTANCE: usize = 1;
// One effect instance has one capture anchor. All backdrop captures emitted
// for that instance share its checkpoint dependencies and scene position, so
// monotonic scene_cursor permits at most one physical checkpoint advance per
// dependent instance. The first ordered instance has no prior checkpoint.
const MAX_CHECKPOINT_SCENE_REPLAY_SPANS_PER_GRAPH_SCOPE: usize =
    MAX_EFFECT_INSTANCES_PER_OUTPUT.saturating_sub(1);
// This diagnostic-only cap keeps command timestamp reservation bounded. It is
// not a physical upper bound on scene commands.
const MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE: usize = 128;

const EXPECTED_TIMING_SPANS_PER_GRAPH_SCOPE: usize = 1
    + MAX_EFFECT_INSTANCES_PER_OUTPUT
        * (CURRENT_PASSES_PER_BLUR_INSTANCE + COMPOSITE_SCENE_REPLAY_SPANS_PER_INSTANCE)
    + MAX_CHECKPOINT_SCENE_REPLAY_SPANS_PER_GRAPH_SCOPE;
const EXPECTED_TIMING_SPANS: usize =
    EXPECTED_IN_FLIGHT_GRAPH_SCOPES * EXPECTED_TIMING_SPANS_PER_GRAPH_SCOPE;
const TIMING_SPAN_BACKLOG_RESERVE: usize = 256;
const TIMING_SPAN_POOL_CAPACITY: usize = EXPECTED_TIMING_SPANS + TIMING_SPAN_BACKLOG_RESERVE;
const TIMING_QUERY_OBJECT_CAPACITY: usize =
    query_object_capacity(TIMING_SPAN_POOL_CAPACITY).unwrap();
const DIAGNOSTIC_EXPECTED_TIMING_SPANS: usize = EXPECTED_TIMING_SPANS
    + EXPECTED_IN_FLIGHT_GRAPH_SCOPES * MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE;
const DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY: usize =
    DIAGNOSTIC_EXPECTED_TIMING_SPANS + TIMING_SPAN_BACKLOG_RESERVE;
const DIAGNOSTIC_TIMING_QUERY_OBJECT_CAPACITY: usize =
    query_object_capacity(DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY).unwrap();

const fn query_object_capacity(span_capacity: usize) -> Option<usize> {
    span_capacity.checked_mul(2)
}

const _: () = assert!(EXPECTED_TIMING_SPANS <= TIMING_SPAN_POOL_CAPACITY);
const _: () = assert!(TIMING_SPAN_POOL_CAPACITY <= MAX_GRAPH_PASSES);
const _: () = assert!(DIAGNOSTIC_EXPECTED_TIMING_SPANS <= DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY);
const _: () = assert!(DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY <= MAX_GRAPH_PASSES);
const _: () = assert!(DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY <= usize::MAX / 2);
const _: () = assert!(
    TIMING_QUERY_OBJECT_CAPACITY == query_object_capacity(TIMING_SPAN_POOL_CAPACITY).unwrap()
);
const _: () = assert!(
    DIAGNOSTIC_TIMING_QUERY_OBJECT_CAPACITY
        == query_object_capacity(DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY).unwrap()
);

fn gpu_timing_requested(value: Option<&OsStr>) -> bool {
    value == Some(OsStr::new("1"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ProfilerConfig {
    gpu_timing_enabled: bool,
    stall_diagnostics_enabled: bool,
}

impl ProfilerConfig {
    fn from_environment() -> Self {
        let gpu_timing_enabled = gpu_timing_requested(std::env::var_os(GPU_TIMING_ENV).as_deref());
        let stall_diagnostics_enabled = gpu_timing_enabled
            && gpu_timing_requested(std::env::var_os(GPU_STALL_DIAGNOSTICS_ENV).as_deref());
        Self {
            gpu_timing_enabled,
            stall_diagnostics_enabled,
        }
    }

    const fn span_pool_capacity(self) -> usize {
        if self.stall_diagnostics_enabled {
            DIAGNOSTIC_TIMING_SPAN_POOL_CAPACITY
        } else {
            TIMING_SPAN_POOL_CAPACITY
        }
    }
}

fn discover_gpu_memory_info_support(
    diagnostics_enabled: bool,
    supported_extensions: impl FnOnce() -> bool,
) -> bool {
    diagnostics_enabled && supported_extensions()
}

fn elapsed_ns(start: Option<Instant>) -> u64 {
    start.map_or(0, |start| {
        start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
    })
}

fn scene_replay_summary_is_complete(
    evidence_available: bool,
    expected_spans: usize,
    resolved_spans: usize,
) -> bool {
    evidence_available && expected_spans == resolved_spans
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProfilerStateKind {
    Disabled,
    Unsupported,
    Active,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SlotPhase {
    Free,
    Open,
    Pending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SpanToken {
    slot: usize,
    generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GraphTimingScope {
    scope_id: u64,
    total: SpanToken,
    frame_id: Option<u64>,
    host_start: Option<Instant>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TimingScopeRole {
    EffectGraph,
    PrecomputedBuild,
}

impl TimingScopeRole {
    const fn as_str(self) -> &'static str {
        match self {
            Self::EffectGraph => "effect_graph",
            Self::PrecomputedBuild => "precomputed_build",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TimingSpanPurpose {
    Total,
    Pass,
    SceneReplay(SceneReplayTimingReason),
    CheckpointReplayCommand,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SceneReplayTimingReason {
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
    const fn as_str(self) -> &'static str {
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
struct CheckpointReplayCommandHostTiming {
    total_host_cpu_ns: u64,
    execute_host_cpu_ns: u64,
    begin_query_submit_host_cpu_ns: u64,
    end_query_submit_host_cpu_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CheckpointReplayCommandGpuTimingEvent {
    frame_id: Option<u64>,
    scope_id: u64,
    metadata: CheckpointReplayCommandTimingMetadata,
    draw_calls: usize,
    gpu_ns: u64,
    host: CheckpointReplayCommandHostTiming,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MaxCheckpointReplayCommandTiming {
    event: CheckpointReplayCommandGpuTimingEvent,
}

#[derive(Debug)]
struct CheckpointReplayCommandTimingAggregate {
    timing_available: bool,
    budget_reserved: usize,
    budget_exhausted: bool,
    expected_spans: usize,
    resolved_spans: usize,
    gpu_ns: u64,
    host_cpu_ns: u64,
    max: Option<MaxCheckpointReplayCommandTiming>,
    resolved_events: Vec<CheckpointReplayCommandGpuTimingEvent>,
}

impl CheckpointReplayCommandTimingAggregate {
    fn enabled() -> Self {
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
    token: SpanToken,
    host_start: Option<Instant>,
    execute_host_start: Option<Instant>,
    begin_query_submit_host_cpu_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckpointReplayCommandTimingContext {
    pub(crate) scope: GraphTimingScope,
    parent: CheckpointSceneReplayTimingSpan,
    pub(crate) owner_pass_id: u64,
    pub(crate) owner_instance_id: u64,
    pub(crate) owner_kind: RenderPassKind,
    pub(crate) checkpoint_count: usize,
    reserved_command_count: usize,
    opened_command_count: usize,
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
struct SceneReplayTimingMetadata {
    reason: SceneReplayTimingReason,
    work: SceneReplayWork,
    owner_kind: RenderPassKind,
    checkpoint_count: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SceneReplayTimingAggregate {
    timing_available: bool,
    expected_spans: usize,
    resolved_spans: usize,
    gpu_ns: u64,
    host_cpu_ns: u64,
    scene_scan_pairs: usize,
    commands_executed: usize,
    draw_calls: usize,
    texture_binds: usize,
    max: Option<MaxSceneReplayTiming>,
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
struct CaptureGpuTimingEvent {
    frame_id: Option<u64>,
    pass_id: Option<u64>,
    instance_id: Option<u64>,
    kind: RenderPassKind,
    mode: CaptureTimingMode,
    checkpoint_count: usize,
    pixels: u64,
    duration_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ReplayCaptureExecutionDetail {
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
    pub(crate) effect_pixels: u64,
    pub(crate) damage_rect_count: usize,
    pub(crate) damage_bbox_pixels: u64,
    pub(crate) target_width: u32,
    pub(crate) target_height: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct EffectPassHostTiming {
    total_host_ns: u64,
    execute_host_ns: u64,
    begin_query_submit_host_ns: u64,
    end_query_submit_host_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct GpuMemoryInfoSample {
    gpu_memory_info_available: bool,
    gpu_memory_current_available_kib: u64,
    gpu_memory_eviction_count: u64,
    gpu_memory_evicted_kib: u64,
    gpu_memory_eviction_delta_known: bool,
    gpu_memory_eviction_count_delta: u64,
    gpu_memory_evicted_kib_delta: u64,
    gpu_memory_sample_host_cpu_ns: u64,
}

#[derive(Default)]
struct GpuMemoryInfoTracker {
    previous_evictions: Option<(u64, u64)>,
}

impl GpuMemoryInfoTracker {
    fn sample(
        &mut self,
        available: bool,
        mut query: impl FnMut(u32) -> i32,
    ) -> GpuMemoryInfoSample {
        if !available {
            return GpuMemoryInfoSample::default();
        }

        let sample_start = Instant::now();
        let current_available_kib =
            query(GPU_MEMORY_INFO_CURRENT_AVAILABLE_VIDMEM_NVX).max(0) as u64;
        let eviction_count = query(GPU_MEMORY_INFO_EVICTION_COUNT_NVX).max(0) as u64;
        let evicted_kib = query(GPU_MEMORY_INFO_EVICTED_MEMORY_NVX).max(0) as u64;
        let gpu_memory_sample_host_cpu_ns = elapsed_ns(Some(sample_start));
        let (delta_known, eviction_count_delta, evicted_kib_delta) = self
            .previous_evictions
            .map_or((false, 0, 0), |(previous_count, previous_kib)| {
                if eviction_count >= previous_count && evicted_kib >= previous_kib {
                    (
                        true,
                        eviction_count - previous_count,
                        evicted_kib - previous_kib,
                    )
                } else {
                    (false, 0, 0)
                }
            });
        self.previous_evictions = Some((eviction_count, evicted_kib));

        GpuMemoryInfoSample {
            gpu_memory_info_available: true,
            gpu_memory_current_available_kib: current_available_kib,
            gpu_memory_eviction_count: eviction_count,
            gpu_memory_evicted_kib: evicted_kib,
            gpu_memory_eviction_delta_known: delta_known,
            gpu_memory_eviction_count_delta: eviction_count_delta,
            gpu_memory_evicted_kib_delta: evicted_kib_delta,
            gpu_memory_sample_host_cpu_ns,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct GpuTimingDiagnosticsRecord {
    enabled: bool,
    effect_graph_host_cpu_ns: u64,
    effect_pass_host_cpu_ns: u64,
    gpu_memory: GpuMemoryInfoSample,
    max_host_effect_pass: Option<MaxHostEffectPassTiming>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TimingSpanMetadata {
    scope_id: u64,
    frame_id: Option<u64>,
    pass_id: Option<u64>,
    instance_id: Option<u64>,
    purpose: TimingSpanPurpose,
    kind: Option<oblivion_one::effects::RenderPassKind>,
    work: PassTimingWork,
    capture: Option<CaptureTimingMetadata>,
    replay_execution: Option<ReplayCaptureExecutionDetail>,
    host_timing: Option<EffectPassHostTiming>,
    scene_replay: Option<SceneReplayTimingMetadata>,
    scene_replay_execution: Option<SceneReplayExecutionDetail>,
    checkpoint_command: Option<CheckpointReplayCommandTimingMetadata>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PollOutcome {
    Empty,
    NotReady,
    Ready {
        duration_ns: Option<u64>,
        record: Option<GpuTimingRecord>,
    },
    Invalid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QueryResolution {
    Unavailable,
    Disjoint,
    Ready((u64, u64)),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TimingCategory {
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
    const fn index(self) -> usize {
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

    fn from_render_pass_kind(kind: oblivion_one::effects::RenderPassKind) -> Self {
        match kind {
            RenderPassKind::SceneCapture => Self::SceneCapture,
            RenderPassKind::SurfaceCapture => Self::SurfaceCapture,
            RenderPassKind::NormalizeInput => Self::NormalizeInput,
            RenderPassKind::DualKawaseDownsample => Self::DualKawaseDownsample,
            RenderPassKind::DualKawaseUpsample => Self::DualKawaseUpsample,
            RenderPassKind::Fragment => Self::Fragment,
            RenderPassKind::Blend => Self::Blend,
            RenderPassKind::Mask => Self::Mask,
            RenderPassKind::Composite => Self::Composite,
            RenderPassKind::OutputPostProcess => Self::OutputPostProcess,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MaxCapturePassTiming {
    duration_ns: u64,
    pass_id: u64,
    instance_id: u64,
    kind: RenderPassKind,
    mode: CaptureTimingMode,
    effect_pixels: u64,
    checkpoint_count: usize,
    replay_execution: Option<ReplayCaptureExecutionDetail>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MaxEffectPassTiming {
    duration_ns: u64,
    pass_id: u64,
    instance_id: u64,
    kind: RenderPassKind,
    effect_pixels: u64,
    damage_rect_count: usize,
    damage_bbox_pixels: u64,
    target_width: u32,
    target_height: u32,
    capture_mode: Option<CaptureTimingMode>,
    host_timing: Option<EffectPassHostTiming>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MaxHostEffectPassTiming {
    total_host_ns: u64,
    pass_id: u64,
    instance_id: u64,
    kind: RenderPassKind,
    gpu_duration_ns: u64,
    execute_host_ns: u64,
    begin_query_submit_host_ns: u64,
    end_query_submit_host_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MaxSceneReplayTiming {
    duration_ns: u64,
    owner_pass_id: u64,
    owner_instance_id: u64,
    kind: RenderPassKind,
    checkpoint_count: usize,
    command_start: usize,
    command_end: usize,
    command_count: usize,
    scene_commands_total: usize,
    active_work_rects: usize,
    active_work_pixels: u64,
    command_region_pairs: usize,
    scene_scan_pairs: usize,
    pending_checkpoint_requirements: usize,
    host_cpu_ns: u64,
    commands_considered: usize,
    commands_executed: usize,
    draw_calls: usize,
    texture_binds: usize,
    scene_vbo_uploads: usize,
    scene_vbo_upload_bytes: usize,
}

type MaxCompositeSceneReplayTiming = MaxSceneReplayTiming;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TimedPassBoundary {
    pass_id: u64,
    instance_id: u64,
    kind: RenderPassKind,
    capture_mode: Option<CaptureTimingMode>,
    checkpoint_count: usize,
}

impl TimedPassBoundary {
    fn from_metadata(metadata: TimingSpanMetadata, kind: RenderPassKind) -> Option<Self> {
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
struct TimedPassEndpoint {
    timestamp_ns: u64,
    boundary: TimedPassBoundary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GraphGapPosition {
    None,
    Pre,
    Inter,
    Post,
}

impl GraphGapPosition {
    const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pre => "pre",
            Self::Inter => "inter",
            Self::Post => "post",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GraphGapTiming {
    duration_ns: u64,
    position: GraphGapPosition,
    after: Option<TimedPassBoundary>,
    before: Option<TimedPassBoundary>,
}

impl GraphGapTiming {
    const fn unavailable() -> Self {
        Self {
            duration_ns: 0,
            position: GraphGapPosition::None,
            after: None,
            before: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GpuTimingRecord {
    frame_id: Option<u64>,
    scope_id: u64,
    scope_role: TimingScopeRole,
    total_ns: u64,
    durations_ns: [u64; 10],
    pixels: [u64; 10],
    timed_passes: usize,
    dropped_passes: usize,
    query_pool_capacity: usize,
    query_pool_high_water: usize,
    dropped_spans: usize,
    disjoint_invalidated_spans: usize,
    scene_capture_ns: u64,
    surface_capture_ns: u64,
    replay_capture_ns: u64,
    framebuffer_capture_ns: u64,
    framebuffer_blit_capture_ns: u64,
    framebuffer_shader_copy_capture_ns: u64,
    checkpoint_capture_ns: u64,
    scene_capture_passes: usize,
    surface_capture_passes: usize,
    replay_capture_passes: usize,
    framebuffer_capture_passes: usize,
    framebuffer_blit_capture_passes: usize,
    framebuffer_shader_copy_capture_passes: usize,
    checkpoint_capture_passes: usize,
    scene_capture_pixels: u64,
    surface_capture_pixels: u64,
    replay_capture_pixels: u64,
    framebuffer_capture_pixels: u64,
    framebuffer_blit_capture_pixels: u64,
    framebuffer_shader_copy_capture_pixels: u64,
    checkpoint_capture_pixels: u64,
    capture_execution_pixels: u64,
    scene_capture_execution_pixels: u64,
    surface_capture_execution_pixels: u64,
    replay_capture_execution_pixels: u64,
    framebuffer_capture_execution_pixels: u64,
    framebuffer_shader_copy_capture_execution_pixels: u64,
    checkpoint_capture_execution_pixels: u64,
    replay_capture_execution_passes: usize,
    framebuffer_capture_execution_passes: usize,
    checkpoint_capture_execution_passes: usize,
    replay_capture_commands: usize,
    checkpoint_dependency_edges: usize,
    replay_capture_materialization_rects: usize,
    replay_capture_execution_regions: usize,
    replay_capture_disjoint_overflows: usize,
    replay_capture_command_region_pairs: usize,
    replay_capture_scene_scan_pairs: usize,
    replay_capture_planner_commands_visited: usize,
    replay_capture_planner_commands_drawable: usize,
    replay_capture_commands_executed: usize,
    replay_capture_draw_calls: usize,
    replay_capture_host_cpu_ns: u64,
    replay_capture_selection_cpu_ns: u64,
    replay_capture_visibility_cpu_ns: u64,
    replay_capture_draw_submit_cpu_ns: u64,
    composite_scene_replay_timing_available: bool,
    composite_scene_replay_expected_spans: usize,
    composite_scene_replay_resolved_spans: usize,
    composite_scene_replay_gpu_ns: u64,
    composite_scene_replay_host_cpu_ns: u64,
    composite_scene_replay_scene_scan_pairs: usize,
    composite_scene_replay_commands_executed: usize,
    composite_scene_replay_draw_calls: usize,
    composite_scene_replay_texture_binds: usize,
    checkpoint_scene_replay_timing_available: bool,
    checkpoint_scene_replay_expected_spans: usize,
    checkpoint_scene_replay_resolved_spans: usize,
    checkpoint_scene_replay_gpu_ns: u64,
    checkpoint_scene_replay_host_cpu_ns: u64,
    checkpoint_scene_replay_scene_scan_pairs: usize,
    checkpoint_scene_replay_commands_executed: usize,
    checkpoint_scene_replay_draw_calls: usize,
    checkpoint_scene_replay_texture_binds: usize,
    checkpoint_replay_command_timing_enabled: bool,
    checkpoint_replay_command_timing_available: bool,
    checkpoint_replay_command_budget_limit: usize,
    checkpoint_replay_command_budget_reserved: usize,
    checkpoint_replay_command_budget_exhausted: bool,
    checkpoint_replay_command_expected_spans: usize,
    checkpoint_replay_command_resolved_spans: usize,
    checkpoint_replay_command_gpu_ns: u64,
    checkpoint_replay_command_host_cpu_ns: u64,
    checkpoint_replay_command_residual_available: bool,
    checkpoint_replay_command_residual_ns: u64,
    max_checkpoint_replay_command: Option<MaxCheckpointReplayCommandTiming>,
    graph_residual_attribution_available: bool,
    scene_replay_attributed_ns: u64,
    graph_residual_unattributed_ns: u64,
    capture_execution_summary_available: bool,
    checkpoint_cache_hits: usize,
    checkpoint_cache_full_refreshes: usize,
    checkpoint_cache_zero_copy_hits: usize,
    checkpoint_cache_update_pixels: u64,
    checkpoint_cache_domain_pixels: u64,
    checkpoint_cache_saved_pixels: u64,
    replay_capture_cache_hits: usize,
    replay_capture_cache_full_refreshes: usize,
    replay_capture_cache_zero_copy_hits: usize,
    replay_capture_cache_update_pixels: u64,
    replay_capture_cache_domain_pixels: u64,
    replay_capture_cache_saved_pixels: u64,
    checkpoint_causal_proven_unchanged: usize,
    checkpoint_causal_unproven: usize,
    checkpoint_causal_dependency_changed: usize,
    checkpoint_causal_scene_prefix_changed: usize,
    checkpoint_cache_entries: usize,
    checkpoint_cache_bytes: u64,
    checkpoint_cache_admission: CheckpointCacheAdmissionStats,
    capture_downsample_fusion_candidates: usize,
    capture_downsample_fusion_executed: usize,
    capture_downsample_fusion_elided_capture_pixels: u64,
    capture_downsample_fusion_output_pixels: u64,
    capture_downsample_fusion_ineligible: usize,
    max_capture_pass: Option<MaxCapturePassTiming>,
    max_effect_pass: Option<MaxEffectPassTiming>,
    max_composite_scene_replay: Option<MaxCompositeSceneReplayTiming>,
    max_checkpoint_scene_replay: Option<MaxSceneReplayTiming>,
    diagnostics: GpuTimingDiagnosticsRecord,
    graph_gap_attribution_available: bool,
    max_graph_gap: GraphGapTiming,
}

impl GpuTimingRecord {
    fn capture_ns(&self) -> u64 {
        self.durations_ns[TimingCategory::SceneCapture.index()]
            .saturating_add(self.durations_ns[TimingCategory::SurfaceCapture.index()])
    }

    fn pass_timed_ns(&self) -> u64 {
        self.durations_ns
            .iter()
            .copied()
            .fold(0, u64::saturating_add)
    }

    fn graph_unattributed_ns(&self) -> u64 {
        self.total_ns.saturating_sub(self.pass_timed_ns())
    }
}

#[derive(Clone, Copy, Debug)]
struct SlotState {
    phase: SlotPhase,
    generation: u64,
    metadata: Option<TimingSpanMetadata>,
}

#[derive(Clone, Copy, Debug)]
struct PendingSpan {
    token: SpanToken,
    metadata: TimingSpanMetadata,
}

#[derive(Debug)]
struct GraphAggregate {
    scope_id: u64,
    frame_id: Option<u64>,
    scope_role: TimingScopeRole,
    durations_ns: [u64; 10],
    pixels: [u64; 10],
    timed_passes: usize,
    dropped_passes: usize,
    scene_capture_ns: u64,
    surface_capture_ns: u64,
    replay_capture_ns: u64,
    framebuffer_capture_ns: u64,
    framebuffer_blit_capture_ns: u64,
    framebuffer_shader_copy_capture_ns: u64,
    checkpoint_capture_ns: u64,
    scene_capture_passes: usize,
    surface_capture_passes: usize,
    replay_capture_passes: usize,
    framebuffer_capture_passes: usize,
    framebuffer_blit_capture_passes: usize,
    framebuffer_shader_copy_capture_passes: usize,
    checkpoint_capture_passes: usize,
    scene_capture_pixels: u64,
    surface_capture_pixels: u64,
    replay_capture_pixels: u64,
    framebuffer_capture_pixels: u64,
    framebuffer_blit_capture_pixels: u64,
    framebuffer_shader_copy_capture_pixels: u64,
    checkpoint_capture_pixels: u64,
    capture_execution: Option<CaptureExecutionTimingSummary>,
    max_capture_pass: Option<MaxCapturePassTiming>,
    max_effect_pass: Option<MaxEffectPassTiming>,
    composite_scene_replay: SceneReplayTimingAggregate,
    checkpoint_scene_replay: SceneReplayTimingAggregate,
    checkpoint_replay_commands: Option<CheckpointReplayCommandTimingAggregate>,
    diagnostics: GpuTimingDiagnosticsRecord,
    graph_gap_timeline_valid: bool,
    first_pass_start: Option<TimedPassEndpoint>,
    last_pass_end: Option<TimedPassEndpoint>,
    max_inter_pass_gap: Option<GraphGapTiming>,
}

impl GraphAggregate {
    fn scene_replay_mut(
        &mut self,
        reason: SceneReplayTimingReason,
    ) -> &mut SceneReplayTimingAggregate {
        match reason {
            SceneReplayTimingReason::CompositeAdvance => &mut self.composite_scene_replay,
            SceneReplayTimingReason::CheckpointDependency => &mut self.checkpoint_scene_replay,
        }
    }

    fn scene_replay(&self, reason: SceneReplayTimingReason) -> &SceneReplayTimingAggregate {
        match reason {
            SceneReplayTimingReason::CompositeAdvance => &self.composite_scene_replay,
            SceneReplayTimingReason::CheckpointDependency => &self.checkpoint_scene_replay,
        }
    }

    fn record_pass_interval(&mut self, start_ns: u64, end_ns: u64, boundary: TimedPassBoundary) {
        if !self.graph_gap_timeline_valid {
            return;
        }
        let current_start = TimedPassEndpoint {
            timestamp_ns: start_ns,
            boundary,
        };
        let current_end = TimedPassEndpoint {
            timestamp_ns: end_ns,
            boundary,
        };
        let Some(previous_end) = self.last_pass_end else {
            self.first_pass_start = Some(current_start);
            self.last_pass_end = Some(current_end);
            return;
        };
        if start_ns < previous_end.timestamp_ns {
            self.graph_gap_timeline_valid = false;
            return;
        }
        let candidate = GraphGapTiming {
            duration_ns: start_ns - previous_end.timestamp_ns,
            position: GraphGapPosition::Inter,
            after: Some(previous_end.boundary),
            before: Some(boundary),
        };
        if self
            .max_inter_pass_gap
            .is_none_or(|current| candidate.duration_ns > current.duration_ns)
        {
            self.max_inter_pass_gap = Some(candidate);
        }
        self.last_pass_end = Some(current_end);
    }

    fn graph_gap_attribution(
        &self,
        total_start_ns: u64,
        total_end_ns: u64,
    ) -> (bool, GraphGapTiming) {
        if !self.graph_gap_timeline_valid || self.dropped_passes != 0 || self.timed_passes == 0 {
            return (false, GraphGapTiming::unavailable());
        }
        let (Some(first), Some(last)) = (self.first_pass_start, self.last_pass_end) else {
            return (false, GraphGapTiming::unavailable());
        };
        if first.timestamp_ns < total_start_ns || last.timestamp_ns > total_end_ns {
            return (false, GraphGapTiming::unavailable());
        }

        let mut largest = GraphGapTiming {
            duration_ns: first.timestamp_ns - total_start_ns,
            position: GraphGapPosition::Pre,
            after: None,
            before: Some(first.boundary),
        };
        if let Some(inter) = self.max_inter_pass_gap
            && inter.duration_ns > largest.duration_ns
        {
            largest = inter;
        }
        let post = GraphGapTiming {
            duration_ns: total_end_ns - last.timestamp_ns,
            position: GraphGapPosition::Post,
            after: Some(last.boundary),
            before: None,
        };
        if post.duration_ns > largest.duration_ns {
            largest = post;
        }
        (true, largest)
    }
}

#[derive(Debug)]
struct TimingState {
    enabled: bool,
    slots: Vec<SlotState>,
    free_slots: Vec<usize>,
    pending: VecDeque<PendingSpan>,
    aggregates: Vec<GraphAggregate>,
    next_scope_id: u64,
    dropped_spans: usize,
    high_water: usize,
    disjoint_invalidated_spans: usize,
    capture_gpu_timing_events: Vec<CaptureGpuTimingEvent>,
    completed_checkpoint_replay_command_events:
        VecDeque<Vec<CheckpointReplayCommandGpuTimingEvent>>,
    #[cfg(test)]
    read_count: usize,
}

impl TimingState {
    #[cfg(test)]
    fn disabled() -> Self {
        Self {
            enabled: false,
            slots: Vec::new(),
            free_slots: Vec::new(),
            pending: VecDeque::new(),
            aggregates: Vec::new(),
            next_scope_id: 1,
            dropped_spans: 0,
            high_water: 0,
            disjoint_invalidated_spans: 0,
            capture_gpu_timing_events: Vec::new(),
            completed_checkpoint_replay_command_events: VecDeque::new(),
            #[cfg(test)]
            read_count: 0,
        }
    }

    #[cfg(test)]
    fn active_for_test(capacity: usize) -> Self {
        Self::active(capacity)
    }

    fn active(capacity: usize) -> Self {
        let mut free_slots = (0..capacity).collect::<Vec<_>>();
        free_slots.reverse();
        Self {
            enabled: true,
            slots: vec![
                SlotState {
                    phase: SlotPhase::Free,
                    generation: 0,
                    metadata: None,
                };
                capacity
            ],
            free_slots,
            pending: VecDeque::new(),
            aggregates: Vec::with_capacity(capacity),
            next_scope_id: 1,
            dropped_spans: 0,
            high_water: 0,
            disjoint_invalidated_spans: 0,
            capture_gpu_timing_events: Vec::new(),
            completed_checkpoint_replay_command_events: VecDeque::new(),
            #[cfg(test)]
            read_count: 0,
        }
    }

    #[cfg(test)]
    fn begin_scope(&mut self, frame_id: Option<u64>) -> Option<GraphTimingScope> {
        self.begin_scope_with_role(frame_id, TimingScopeRole::EffectGraph)
    }

    fn begin_scope_with_role(
        &mut self,
        frame_id: Option<u64>,
        scope_role: TimingScopeRole,
    ) -> Option<GraphTimingScope> {
        if !self.enabled {
            return None;
        }
        let scope_id = self.next_scope_id;
        self.next_scope_id = self.next_scope_id.saturating_add(1);
        let token = self.allocate_span(TimingSpanMetadata {
            scope_id,
            frame_id,
            pass_id: None,
            instance_id: None,
            purpose: TimingSpanPurpose::Total,
            kind: None,
            work: PassTimingWork::default(),
            capture: None,
            replay_execution: None,
            host_timing: None,
            scene_replay: None,
            scene_replay_execution: None,
            checkpoint_command: None,
        });
        let token = token?;
        self.aggregates.push(GraphAggregate {
            scope_id,
            frame_id,
            scope_role,
            durations_ns: [0; 10],
            pixels: [0; 10],
            timed_passes: 0,
            dropped_passes: 0,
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
            checkpoint_capture_passes: 0,
            scene_capture_pixels: 0,
            surface_capture_pixels: 0,
            replay_capture_pixels: 0,
            framebuffer_capture_pixels: 0,
            framebuffer_blit_capture_pixels: 0,
            framebuffer_shader_copy_capture_pixels: 0,
            checkpoint_capture_pixels: 0,
            capture_execution: None,
            max_capture_pass: None,
            max_effect_pass: None,
            composite_scene_replay: SceneReplayTimingAggregate::default(),
            checkpoint_scene_replay: SceneReplayTimingAggregate::default(),
            checkpoint_replay_commands: None,
            diagnostics: GpuTimingDiagnosticsRecord::default(),
            graph_gap_timeline_valid: true,
            first_pass_start: None,
            last_pass_end: None,
            max_inter_pass_gap: None,
        });
        Some(GraphTimingScope {
            scope_id,
            total: token,
            frame_id,
            host_start: None,
        })
    }

    fn begin_pass(
        &mut self,
        scope: GraphTimingScope,
        metadata: TimingSpanMetadata,
    ) -> Option<SpanToken> {
        if !self.enabled || !self.has_scope(scope.scope_id) {
            return None;
        }
        let token = self.allocate_span(TimingSpanMetadata {
            scope_id: scope.scope_id,
            ..metadata
        });
        if token.is_none()
            && let Some(aggregate) = self
                .aggregates
                .iter_mut()
                .find(|aggregate| aggregate.scope_id == scope.scope_id)
        {
            aggregate.dropped_passes = aggregate.dropped_passes.saturating_add(1);
            aggregate.graph_gap_timeline_valid = false;
        }
        if let Some(token) = token {
            debug_assert_eq!(metadata.purpose, TimingSpanPurpose::Pass);
            Some(token)
        } else {
            None
        }
    }

    fn begin_composite_scene_replay(
        &mut self,
        scope: GraphTimingScope,
        owner_pass_id: u64,
        owner_instance_id: u64,
        work: CompositeSceneReplayWork,
    ) -> Option<SpanToken> {
        self.begin_scene_replay(
            scope,
            owner_pass_id,
            owner_instance_id,
            SceneReplayTimingReason::CompositeAdvance,
            RenderPassKind::Composite,
            0,
            work,
        )
    }

    fn begin_checkpoint_scene_replay(
        &mut self,
        scope: GraphTimingScope,
        owner_pass_id: u64,
        owner_instance_id: u64,
        owner_kind: RenderPassKind,
        checkpoint_count: usize,
        work: SceneReplayWork,
    ) -> Option<SpanToken> {
        debug_assert!(matches!(
            owner_kind,
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
        ));
        debug_assert!(checkpoint_count > 0);
        let token = self.begin_scene_replay(
            scope,
            owner_pass_id,
            owner_instance_id,
            SceneReplayTimingReason::CheckpointDependency,
            owner_kind,
            checkpoint_count,
            work,
        );
        if token.is_none() {
            self.invalidate_checkpoint_replay_command_attribution(scope.scope_id, false);
        }
        token
    }

    fn begin_scene_replay(
        &mut self,
        scope: GraphTimingScope,
        owner_pass_id: u64,
        owner_instance_id: u64,
        reason: SceneReplayTimingReason,
        owner_kind: RenderPassKind,
        checkpoint_count: usize,
        work: SceneReplayWork,
    ) -> Option<SpanToken> {
        if !self.enabled || !self.has_scope(scope.scope_id) {
            return None;
        }
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        else {
            return None;
        };
        let replay_summary = aggregate.scene_replay_mut(reason);
        replay_summary.expected_spans = replay_summary.expected_spans.saturating_add(1);
        let token = self.allocate_span(TimingSpanMetadata {
            scope_id: scope.scope_id,
            frame_id: scope.frame_id,
            pass_id: Some(owner_pass_id),
            instance_id: Some(owner_instance_id),
            purpose: TimingSpanPurpose::SceneReplay(reason),
            kind: None,
            work: PassTimingWork::default(),
            capture: None,
            replay_execution: None,
            host_timing: None,
            scene_replay: Some(SceneReplayTimingMetadata {
                reason,
                work,
                owner_kind,
                checkpoint_count,
            }),
            scene_replay_execution: None,
            checkpoint_command: None,
        });
        if token.is_none()
            && let Some(aggregate) = self
                .aggregates
                .iter_mut()
                .find(|aggregate| aggregate.scope_id == scope.scope_id)
        {
            aggregate.scene_replay_mut(reason).timing_available = false;
        }
        token
    }

    fn allocate_span(&mut self, metadata: TimingSpanMetadata) -> Option<SpanToken> {
        let Some(slot) = self.free_slots.pop() else {
            self.dropped_spans = self.dropped_spans.saturating_add(1);
            return None;
        };
        let used_slots = self.slots.len().saturating_sub(self.free_slots.len());
        let state = &mut self.slots[slot];
        state.generation = state.generation.saturating_add(1).max(1);
        state.phase = SlotPhase::Open;
        state.metadata = Some(metadata);
        self.high_water = self.high_water.max(used_slots);
        Some(SpanToken {
            slot,
            generation: state.generation,
        })
    }

    fn finish(&mut self, token: SpanToken) -> bool {
        let Some(state) = self.slots.get_mut(token.slot) else {
            return false;
        };
        if state.generation != token.generation || state.phase != SlotPhase::Open {
            return false;
        }
        let Some(metadata) = state.metadata.take() else {
            return false;
        };
        state.phase = SlotPhase::Pending;
        self.pending.push_back(PendingSpan { token, metadata });
        true
    }

    fn is_open(&self, token: SpanToken) -> bool {
        self.slots.get(token.slot).is_some_and(|state| {
            state.phase == SlotPhase::Open && state.generation == token.generation
        })
    }

    fn has_scope(&self, scope_id: u64) -> bool {
        self.aggregates
            .iter()
            .any(|aggregate| aggregate.scope_id == scope_id)
    }

    fn attach_capture_execution_summary(
        &mut self,
        scope: GraphTimingScope,
        summary: CaptureExecutionTimingSummary,
    ) -> bool {
        let owns_finished_total = self.pending.iter().any(|pending| {
            pending.token == scope.total
                && pending.metadata.purpose == TimingSpanPurpose::Total
                && pending.metadata.scope_id == scope.scope_id
        });
        if !owns_finished_total {
            return false;
        }
        if let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        {
            aggregate.capture_execution = Some(summary);
            return true;
        }
        false
    }

    fn set_stall_diagnostics_enabled(&mut self, scope: GraphTimingScope, enabled: bool) -> bool {
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        else {
            return false;
        };
        aggregate.diagnostics.enabled = enabled;
        aggregate.checkpoint_replay_commands =
            enabled.then(CheckpointReplayCommandTimingAggregate::enabled);
        true
    }

    fn reserve_checkpoint_replay_command_budget(
        &mut self,
        scope: GraphTimingScope,
        command_count: usize,
    ) -> bool {
        let Some((timing_available, budget_exhausted, reserved)) = self
            .aggregates
            .iter()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_ref())
            .map(|commands| {
                (
                    commands.timing_available,
                    commands.budget_exhausted,
                    commands.budget_reserved,
                )
            })
        else {
            return false;
        };
        if !timing_available || budget_exhausted {
            return false;
        }
        let Some(next_reserved) = reserved.checked_add(command_count) else {
            self.invalidate_checkpoint_replay_command_attribution(scope.scope_id, true);
            return false;
        };
        if next_reserved > MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE {
            self.invalidate_checkpoint_replay_command_attribution(scope.scope_id, true);
            return false;
        }
        let Some(commands) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_mut())
        else {
            return false;
        };
        commands.budget_reserved = next_reserved;
        true
    }

    fn invalidate_checkpoint_replay_command_attribution(
        &mut self,
        scope_id: u64,
        budget_exhausted: bool,
    ) {
        if let Some(commands) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_mut())
        {
            commands.timing_available = false;
            commands.budget_exhausted |= budget_exhausted;
        }
    }

    fn begin_checkpoint_replay_command(
        &mut self,
        context: &mut CheckpointReplayCommandTimingContext,
        metadata: CheckpointReplayCommandTimingMetadata,
    ) -> Option<SpanToken> {
        let scope_id = context.scope.scope_id;
        let parent_is_open_checkpoint_replay = self
            .slots
            .get(context.parent.token.slot)
            .is_some_and(|slot| {
                slot.generation == context.parent.token.generation
                    && slot.phase == SlotPhase::Open
                    && slot.metadata.is_some_and(|metadata| {
                        metadata.scope_id == scope_id
                            && metadata.frame_id == context.scope.frame_id
                            && metadata.pass_id == Some(context.owner_pass_id)
                            && metadata.instance_id == Some(context.owner_instance_id)
                            && metadata.purpose
                                == TimingSpanPurpose::SceneReplay(
                                    SceneReplayTimingReason::CheckpointDependency,
                                )
                            && metadata.scene_replay.is_some_and(|replay| {
                                replay.owner_kind == context.owner_kind
                                    && replay.checkpoint_count == context.checkpoint_count
                            })
                    })
            });
        if !parent_is_open_checkpoint_replay
            || metadata.owner_pass_id != context.owner_pass_id
            || metadata.owner_instance_id != context.owner_instance_id
            || metadata.owner_kind != context.owner_kind
            || metadata.checkpoint_count != context.checkpoint_count
            || context.opened_command_count >= context.reserved_command_count
            || (metadata.layer == ReplayCommandLayerIdentity::Surface
                && (metadata.surface.is_none() || metadata.resource.is_none()))
        {
            self.invalidate_checkpoint_replay_command_attribution(scope_id, false);
            return None;
        }
        let commands_available = self
            .aggregates
            .iter()
            .find(|aggregate| aggregate.scope_id == scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_ref())
            .is_some_and(|commands| commands.timing_available);
        if !commands_available {
            return None;
        }
        let token = self.allocate_span(TimingSpanMetadata {
            scope_id,
            frame_id: context.scope.frame_id,
            pass_id: Some(context.owner_pass_id),
            instance_id: Some(context.owner_instance_id),
            purpose: TimingSpanPurpose::CheckpointReplayCommand,
            kind: None,
            work: PassTimingWork::default(),
            capture: None,
            replay_execution: None,
            host_timing: None,
            scene_replay: None,
            scene_replay_execution: None,
            checkpoint_command: Some(metadata),
        });
        let Some(token) = token else {
            self.invalidate_checkpoint_replay_command_attribution(scope_id, false);
            return None;
        };
        if let Some(commands) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_mut())
        {
            commands.expected_spans = commands.expected_spans.saturating_add(1);
        }
        context.opened_command_count = context.opened_command_count.saturating_add(1);
        Some(token)
    }

    fn attach_checkpoint_replay_command_execution_detail(
        &mut self,
        token: SpanToken,
        draw_calls: usize,
        host: CheckpointReplayCommandHostTiming,
    ) -> bool {
        let Some(index) = self.pending.iter().position(|pending| {
            pending.token == token
                && pending.metadata.purpose == TimingSpanPurpose::CheckpointReplayCommand
        }) else {
            return false;
        };
        let scope_id = self.pending[index].metadata.scope_id;
        let Some(mut metadata) = self.pending[index].metadata.checkpoint_command else {
            self.invalidate_checkpoint_replay_command_attribution(scope_id, false);
            return false;
        };
        metadata.draw_calls = draw_calls;
        self.pending[index].metadata.checkpoint_command = Some(metadata);
        self.pending[index].metadata.host_timing = Some(EffectPassHostTiming {
            total_host_ns: host.total_host_cpu_ns,
            execute_host_ns: host.execute_host_cpu_ns,
            begin_query_submit_host_ns: host.begin_query_submit_host_cpu_ns,
            end_query_submit_host_ns: host.end_query_submit_host_cpu_ns,
        });
        true
    }

    fn attach_graph_host_cpu_ns(&mut self, scope: GraphTimingScope, duration_ns: u64) -> bool {
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        else {
            return false;
        };
        aggregate.diagnostics.effect_graph_host_cpu_ns = duration_ns;
        true
    }

    fn attach_gpu_memory_sample(
        &mut self,
        scope: GraphTimingScope,
        sample: GpuMemoryInfoSample,
    ) -> bool {
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == scope.scope_id)
        else {
            return false;
        };
        aggregate.diagnostics.gpu_memory = sample;
        true
    }

    fn attach_replay_execution_detail(
        &mut self,
        token: SpanToken,
        detail: Option<ReplayCaptureExecutionDetail>,
    ) -> bool {
        let Some(detail) = detail else {
            return false;
        };
        if let Some(pending) = self.pending.iter_mut().find(|pending| {
            pending.token == token && pending.metadata.purpose == TimingSpanPurpose::Pass
        }) {
            pending.metadata.replay_execution = Some(detail);
            return true;
        }
        false
    }

    fn attach_pass_host_timing(&mut self, token: SpanToken, detail: EffectPassHostTiming) -> bool {
        if let Some(pending) = self.pending.iter_mut().find(|pending| {
            pending.token == token && pending.metadata.purpose == TimingSpanPurpose::Pass
        }) {
            pending.metadata.host_timing = Some(detail);
            return true;
        }
        false
    }

    fn attach_composite_scene_replay_execution_detail(
        &mut self,
        token: SpanToken,
        detail: Option<CompositeSceneReplayExecutionDetail>,
    ) -> bool {
        self.attach_scene_replay_execution_detail(
            token,
            SceneReplayTimingReason::CompositeAdvance,
            detail,
        )
    }

    fn attach_checkpoint_scene_replay_execution_detail(
        &mut self,
        token: SpanToken,
        detail: Option<SceneReplayExecutionDetail>,
    ) -> bool {
        self.attach_scene_replay_execution_detail(
            token,
            SceneReplayTimingReason::CheckpointDependency,
            detail,
        )
    }

    fn attach_scene_replay_execution_detail(
        &mut self,
        token: SpanToken,
        reason: SceneReplayTimingReason,
        detail: Option<SceneReplayExecutionDetail>,
    ) -> bool {
        let Some(detail) = detail else {
            return false;
        };
        if let Some(pending) = self.pending.iter_mut().find(|pending| {
            pending.token == token
                && pending.metadata.purpose == TimingSpanPurpose::SceneReplay(reason)
        }) {
            pending.metadata.scene_replay_execution = Some(detail);
            return true;
        }
        false
    }

    fn drain_capture_gpu_timing_events(&mut self) -> Vec<CaptureGpuTimingEvent> {
        std::mem::take(&mut self.capture_gpu_timing_events)
    }

    fn drain_checkpoint_replay_command_events(
        &mut self,
    ) -> VecDeque<Vec<CheckpointReplayCommandGpuTimingEvent>> {
        std::mem::take(&mut self.completed_checkpoint_replay_command_events)
    }

    fn query_slots(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    fn pending_span_count(&self) -> usize {
        self.pending.len()
    }

    #[cfg(test)]
    fn read_count_for_test(&self) -> usize {
        self.read_count
    }

    #[cfg(test)]
    fn dropped_spans(&self) -> usize {
        self.dropped_spans
    }

    #[cfg(test)]
    fn free_slot_count(&self) -> usize {
        self.free_slots.len()
    }

    #[cfg(test)]
    fn disjoint_invalidated_span_count(&self) -> usize {
        self.disjoint_invalidated_spans
    }

    fn collect_ready_with(
        &mut self,
        max_entries: usize,
        mut resolve_front: impl FnMut(PendingSpan) -> QueryResolution,
        mut on_record: impl FnMut(&GpuTimingRecord),
    ) -> (usize, bool) {
        let mut collected = 0;
        let mut stopped_for_disjoint = false;
        let bound = max_entries.min(self.slots.len());
        while collected < bound {
            let Some(pending) = self.pending.front().copied() else {
                break;
            };
            match resolve_front(pending) {
                QueryResolution::Unavailable => break,
                QueryResolution::Disjoint => {
                    stopped_for_disjoint = true;
                    break;
                }
                QueryResolution::Ready(timestamps) => {
                    match self.poll_front(true, Some(timestamps)) {
                        PollOutcome::Ready {
                            record: Some(record),
                            ..
                        } => on_record(&record),
                        PollOutcome::Ready { .. } | PollOutcome::Invalid => {}
                        PollOutcome::Empty | PollOutcome::NotReady => {
                            debug_assert!(false, "front span disappeared during collection");
                            break;
                        }
                    }
                    collected += 1;
                }
            }
        }
        (collected, stopped_for_disjoint)
    }

    #[cfg(test)]
    fn aggregate_count_for_test(&self) -> usize {
        self.aggregates.len()
    }

    fn poll_front(&mut self, available: bool, timestamps: Option<(u64, u64)>) -> PollOutcome {
        if self.pending.is_empty() {
            return PollOutcome::Empty;
        }
        if !available {
            return PollOutcome::NotReady;
        }
        #[cfg(test)]
        {
            self.read_count = self.read_count.saturating_add(1);
        }
        let pending = self
            .pending
            .pop_front()
            .expect("pending span checked above");
        self.recycle_pending_slot(pending.token);
        let Some((start_ns, end_ns)) = timestamps else {
            self.invalidate_resolved_span(pending.metadata);
            return PollOutcome::Invalid;
        };
        let valid = end_ns >= start_ns;
        if !valid {
            self.invalidate_resolved_span(pending.metadata);
            return PollOutcome::Invalid;
        }
        let duration_ns = end_ns - start_ns;
        let record = match pending.metadata.purpose {
            TimingSpanPurpose::Total => {
                self.finish_total(pending.metadata, start_ns, end_ns, duration_ns)
            }
            TimingSpanPurpose::Pass => {
                self.finish_pass(pending.metadata, start_ns, end_ns, duration_ns);
                None
            }
            TimingSpanPurpose::SceneReplay(reason) => {
                self.finish_scene_replay(pending.metadata, reason, duration_ns);
                None
            }
            TimingSpanPurpose::CheckpointReplayCommand => {
                self.finish_checkpoint_replay_command(pending.metadata, duration_ns);
                None
            }
        };
        PollOutcome::Ready {
            duration_ns: Some(duration_ns),
            record,
        }
    }

    fn recycle_pending_slot(&mut self, token: SpanToken) {
        let state = &mut self.slots[token.slot];
        debug_assert_eq!(state.generation, token.generation);
        debug_assert_eq!(state.phase, SlotPhase::Pending);
        debug_assert!(state.metadata.is_none());
        state.phase = SlotPhase::Free;
        self.free_slots.push(token.slot);
    }

    fn invalidate_resolved_span(&mut self, metadata: TimingSpanMetadata) {
        match metadata.purpose {
            TimingSpanPurpose::Total => {
                self.aggregates
                    .retain(|aggregate| aggregate.scope_id != metadata.scope_id);
            }
            TimingSpanPurpose::Pass => {
                if let Some(aggregate) = self
                    .aggregates
                    .iter_mut()
                    .find(|aggregate| aggregate.scope_id == metadata.scope_id)
                {
                    aggregate.dropped_passes = aggregate.dropped_passes.saturating_add(1);
                    aggregate.graph_gap_timeline_valid = false;
                }
            }
            TimingSpanPurpose::SceneReplay(reason) => {
                if let Some(aggregate) = self
                    .aggregates
                    .iter_mut()
                    .find(|aggregate| aggregate.scope_id == metadata.scope_id)
                {
                    aggregate.scene_replay_mut(reason).timing_available = false;
                }
            }
            TimingSpanPurpose::CheckpointReplayCommand => {
                self.invalidate_checkpoint_replay_command_attribution(metadata.scope_id, false);
            }
        }
    }

    fn finish_checkpoint_replay_command(&mut self, metadata: TimingSpanMetadata, duration_ns: u64) {
        let Some(command_metadata) = metadata.checkpoint_command else {
            self.invalidate_checkpoint_replay_command_attribution(metadata.scope_id, false);
            return;
        };
        let Some(host) = metadata.host_timing else {
            self.invalidate_checkpoint_replay_command_attribution(metadata.scope_id, false);
            return;
        };
        let Some(commands) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == metadata.scope_id)
            .and_then(|aggregate| aggregate.checkpoint_replay_commands.as_mut())
        else {
            return;
        };
        let Some(gpu_ns) = commands.gpu_ns.checked_add(duration_ns) else {
            commands.timing_available = false;
            return;
        };
        let Some(host_cpu_ns) = commands.host_cpu_ns.checked_add(host.total_host_ns) else {
            commands.timing_available = false;
            return;
        };
        let event = CheckpointReplayCommandGpuTimingEvent {
            frame_id: metadata.frame_id,
            scope_id: metadata.scope_id,
            metadata: command_metadata,
            draw_calls: command_metadata.draw_calls,
            gpu_ns: duration_ns,
            host: CheckpointReplayCommandHostTiming {
                total_host_cpu_ns: host.total_host_ns,
                execute_host_cpu_ns: host.execute_host_ns,
                begin_query_submit_host_cpu_ns: host.begin_query_submit_host_ns,
                end_query_submit_host_cpu_ns: host.end_query_submit_host_ns,
            },
        };
        if commands.resolved_events.len() >= MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE {
            commands.timing_available = false;
            return;
        }
        commands.gpu_ns = gpu_ns;
        commands.host_cpu_ns = host_cpu_ns;
        commands.resolved_spans = commands.resolved_spans.saturating_add(1);
        commands.resolved_events.push(event);
        if commands
            .max
            .is_none_or(|current| duration_ns > current.event.gpu_ns)
        {
            commands.max = Some(MaxCheckpointReplayCommandTiming { event });
        }
    }

    fn finish_scene_replay(
        &mut self,
        metadata: TimingSpanMetadata,
        reason: SceneReplayTimingReason,
        duration_ns: u64,
    ) {
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == metadata.scope_id)
        else {
            return;
        };
        let summary = aggregate.scene_replay_mut(reason);
        summary.resolved_spans = summary.resolved_spans.saturating_add(1);
        summary.gpu_ns = summary.gpu_ns.saturating_add(duration_ns);
        let (Some(replay), Some(detail), Some(owner_pass_id), Some(owner_instance_id)) = (
            metadata.scene_replay,
            metadata.scene_replay_execution,
            metadata.pass_id,
            metadata.instance_id,
        ) else {
            summary.timing_available = false;
            return;
        };
        if replay.reason != reason {
            summary.timing_available = false;
            return;
        };
        summary.host_cpu_ns = summary.host_cpu_ns.saturating_add(detail.host_cpu_ns);
        summary.scene_scan_pairs = summary
            .scene_scan_pairs
            .saturating_add(replay.work.scene_scan_pairs);
        summary.commands_executed = summary
            .commands_executed
            .saturating_add(detail.commands_executed);
        summary.draw_calls = summary.draw_calls.saturating_add(detail.draw_calls);
        summary.texture_binds = summary.texture_binds.saturating_add(detail.texture_binds);
        let candidate = MaxSceneReplayTiming {
            duration_ns,
            owner_pass_id,
            owner_instance_id,
            kind: replay.owner_kind,
            checkpoint_count: replay.checkpoint_count,
            command_start: replay.work.command_start,
            command_end: replay.work.command_end,
            command_count: replay.work.command_count,
            scene_commands_total: replay.work.scene_commands_total,
            active_work_rects: replay.work.active_work_rects,
            active_work_pixels: replay.work.active_work_pixels,
            command_region_pairs: replay.work.command_region_pairs,
            scene_scan_pairs: replay.work.scene_scan_pairs,
            pending_checkpoint_requirements: replay.work.pending_checkpoint_requirements,
            host_cpu_ns: detail.host_cpu_ns,
            commands_considered: detail.commands_considered,
            commands_executed: detail.commands_executed,
            draw_calls: detail.draw_calls,
            texture_binds: detail.texture_binds,
            scene_vbo_uploads: detail.scene_vbo_uploads,
            scene_vbo_upload_bytes: detail.scene_vbo_upload_bytes,
        };
        if summary
            .max
            .is_none_or(|current| candidate.duration_ns > current.duration_ns)
        {
            summary.max = Some(candidate);
        }
    }

    fn finish_pass(
        &mut self,
        metadata: TimingSpanMetadata,
        start_ns: u64,
        end_ns: u64,
        duration_ns: u64,
    ) {
        let Some(kind) = metadata.kind else {
            if let Some(aggregate) = self
                .aggregates
                .iter_mut()
                .find(|aggregate| aggregate.scope_id == metadata.scope_id)
            {
                aggregate.graph_gap_timeline_valid = false;
            }
            return;
        };
        let Some(aggregate) = self
            .aggregates
            .iter_mut()
            .find(|aggregate| aggregate.scope_id == metadata.scope_id)
        else {
            return;
        };
        if aggregate.graph_gap_timeline_valid {
            if let Some(boundary) = TimedPassBoundary::from_metadata(metadata, kind) {
                aggregate.record_pass_interval(start_ns, end_ns, boundary);
            } else {
                aggregate.graph_gap_timeline_valid = false;
            }
        }
        let category = TimingCategory::from_render_pass_kind(kind);
        let index = category.index();
        aggregate.durations_ns[index] = aggregate.durations_ns[index].saturating_add(duration_ns);
        aggregate.pixels[index] =
            aggregate.pixels[index].saturating_add(metadata.work.effect_pixels);
        aggregate.timed_passes = aggregate.timed_passes.saturating_add(1);
        if let Some(host_timing) = metadata.host_timing {
            aggregate.diagnostics.effect_pass_host_cpu_ns = aggregate
                .diagnostics
                .effect_pass_host_cpu_ns
                .saturating_add(host_timing.total_host_ns);
        }

        let is_capture = matches!(
            kind,
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
        );
        if let (Some(pass_id), Some(instance_id)) = (metadata.pass_id, metadata.instance_id) {
            let candidate = MaxEffectPassTiming {
                duration_ns,
                pass_id,
                instance_id,
                kind,
                effect_pixels: metadata.work.effect_pixels,
                damage_rect_count: metadata.work.damage_rect_count,
                damage_bbox_pixels: metadata.work.damage_bbox_pixels,
                target_width: metadata.work.target_width,
                target_height: metadata.work.target_height,
                capture_mode: if is_capture {
                    metadata.capture.map(|capture| capture.mode)
                } else {
                    None
                },
                host_timing: metadata.host_timing,
            };
            if aggregate
                .max_effect_pass
                .is_none_or(|current| candidate.duration_ns > current.duration_ns)
            {
                aggregate.max_effect_pass = Some(candidate);
            }
            if let Some(host_timing) = metadata.host_timing {
                let candidate = MaxHostEffectPassTiming {
                    total_host_ns: host_timing.total_host_ns,
                    pass_id,
                    instance_id,
                    kind,
                    gpu_duration_ns: duration_ns,
                    execute_host_ns: host_timing.execute_host_ns,
                    begin_query_submit_host_ns: host_timing.begin_query_submit_host_ns,
                    end_query_submit_host_ns: host_timing.end_query_submit_host_ns,
                };
                if aggregate
                    .diagnostics
                    .max_host_effect_pass
                    .is_none_or(|current| candidate.total_host_ns > current.total_host_ns)
                {
                    aggregate.diagnostics.max_host_effect_pass = Some(candidate);
                }
            }
        }
        let Some(capture) = metadata.capture.filter(|_| is_capture) else {
            return;
        };
        self.capture_gpu_timing_events.push(CaptureGpuTimingEvent {
            frame_id: metadata.frame_id,
            pass_id: metadata.pass_id,
            instance_id: metadata.instance_id,
            kind,
            mode: capture.mode,
            checkpoint_count: capture.checkpoint_count,
            pixels: metadata.work.effect_pixels,
            duration_ns,
        });
        match kind {
            RenderPassKind::SceneCapture => {
                aggregate.scene_capture_ns = aggregate.scene_capture_ns.saturating_add(duration_ns);
                aggregate.scene_capture_passes = aggregate.scene_capture_passes.saturating_add(1);
                aggregate.scene_capture_pixels = aggregate
                    .scene_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
            RenderPassKind::SurfaceCapture => {
                aggregate.surface_capture_ns =
                    aggregate.surface_capture_ns.saturating_add(duration_ns);
                aggregate.surface_capture_passes =
                    aggregate.surface_capture_passes.saturating_add(1);
                aggregate.surface_capture_pixels = aggregate
                    .surface_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
            _ => unreachable!("capture metadata filtered to capture pass kinds"),
        }
        match capture.mode {
            CaptureTimingMode::Replay => {
                aggregate.replay_capture_ns =
                    aggregate.replay_capture_ns.saturating_add(duration_ns);
                aggregate.replay_capture_passes = aggregate.replay_capture_passes.saturating_add(1);
                aggregate.replay_capture_pixels = aggregate
                    .replay_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
            CaptureTimingMode::FramebufferBlit => {
                aggregate.framebuffer_capture_ns =
                    aggregate.framebuffer_capture_ns.saturating_add(duration_ns);
                aggregate.framebuffer_capture_passes =
                    aggregate.framebuffer_capture_passes.saturating_add(1);
                aggregate.framebuffer_capture_pixels = aggregate
                    .framebuffer_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
                aggregate.framebuffer_blit_capture_ns = aggregate
                    .framebuffer_blit_capture_ns
                    .saturating_add(duration_ns);
                aggregate.framebuffer_blit_capture_passes =
                    aggregate.framebuffer_blit_capture_passes.saturating_add(1);
                aggregate.framebuffer_blit_capture_pixels = aggregate
                    .framebuffer_blit_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
            CaptureTimingMode::FramebufferShaderCopy => {
                aggregate.framebuffer_capture_ns =
                    aggregate.framebuffer_capture_ns.saturating_add(duration_ns);
                aggregate.framebuffer_capture_passes =
                    aggregate.framebuffer_capture_passes.saturating_add(1);
                aggregate.framebuffer_capture_pixels = aggregate
                    .framebuffer_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
                aggregate.framebuffer_shader_copy_capture_ns = aggregate
                    .framebuffer_shader_copy_capture_ns
                    .saturating_add(duration_ns);
                aggregate.framebuffer_shader_copy_capture_passes = aggregate
                    .framebuffer_shader_copy_capture_passes
                    .saturating_add(1);
                aggregate.framebuffer_shader_copy_capture_pixels = aggregate
                    .framebuffer_shader_copy_capture_pixels
                    .saturating_add(metadata.work.effect_pixels);
            }
        }
        if capture.checkpoint_count > 0 {
            aggregate.checkpoint_capture_ns =
                aggregate.checkpoint_capture_ns.saturating_add(duration_ns);
            aggregate.checkpoint_capture_passes =
                aggregate.checkpoint_capture_passes.saturating_add(1);
            aggregate.checkpoint_capture_pixels = aggregate
                .checkpoint_capture_pixels
                .saturating_add(metadata.work.effect_pixels);
        }
        if let (Some(pass_id), Some(instance_id)) = (metadata.pass_id, metadata.instance_id) {
            let candidate = MaxCapturePassTiming {
                duration_ns,
                pass_id,
                instance_id,
                kind,
                mode: capture.mode,
                effect_pixels: metadata.work.effect_pixels,
                checkpoint_count: capture.checkpoint_count,
                replay_execution: (capture.mode == CaptureTimingMode::Replay)
                    .then_some(metadata.replay_execution)
                    .flatten(),
            };
            if aggregate
                .max_capture_pass
                .is_none_or(|current| candidate.duration_ns > current.duration_ns)
            {
                aggregate.max_capture_pass = Some(candidate);
            }
        }
    }

    fn finish_total(
        &mut self,
        metadata: TimingSpanMetadata,
        total_start_ns: u64,
        total_end_ns: u64,
        total_ns: u64,
    ) -> Option<GpuTimingRecord> {
        let index = self
            .aggregates
            .iter()
            .position(|aggregate| aggregate.scope_id == metadata.scope_id)?;
        let aggregate = self.aggregates.remove(index);
        let (graph_gap_attribution_available, max_graph_gap) =
            aggregate.graph_gap_attribution(total_start_ns, total_end_ns);
        let composite_scene_replay =
            aggregate.scene_replay(SceneReplayTimingReason::CompositeAdvance);
        let checkpoint_scene_replay =
            aggregate.scene_replay(SceneReplayTimingReason::CheckpointDependency);
        let composite_scene_replay_timing_available = scene_replay_summary_is_complete(
            composite_scene_replay.timing_available,
            composite_scene_replay.expected_spans,
            composite_scene_replay.resolved_spans,
        );
        let checkpoint_scene_replay_timing_available = scene_replay_summary_is_complete(
            checkpoint_scene_replay.timing_available,
            checkpoint_scene_replay.expected_spans,
            checkpoint_scene_replay.resolved_spans,
        );
        let command_timing = aggregate.checkpoint_replay_commands.as_ref();
        let command_timing_available = command_timing.is_some_and(|commands| {
            commands.timing_available
                && commands.expected_spans == commands.resolved_spans
                && commands.resolved_events.len() == commands.resolved_spans
                && checkpoint_scene_replay_timing_available
        });
        let command_residual = if command_timing_available {
            checkpoint_scene_replay
                .gpu_ns
                .checked_sub(command_timing.map_or(0, |commands| commands.gpu_ns))
        } else {
            None
        };
        let command_timing_enabled = command_timing.is_some();
        let command_events = command_timing
            .filter(|_| command_timing_available)
            .map(|commands| commands.resolved_events.clone());
        let graph_residual_attribution_available = composite_scene_replay_timing_available
            && checkpoint_scene_replay_timing_available
            && aggregate.dropped_passes == 0;
        let scene_replay_attributed_ns = if graph_residual_attribution_available {
            composite_scene_replay
                .gpu_ns
                .saturating_add(checkpoint_scene_replay.gpu_ns)
        } else {
            0
        };
        let pass_timed_ns = aggregate
            .durations_ns
            .iter()
            .copied()
            .fold(0, u64::saturating_add);
        let graph_residual_unattributed_ns = if graph_residual_attribution_available {
            total_ns
                .saturating_sub(pass_timed_ns)
                .saturating_sub(scene_replay_attributed_ns)
        } else {
            0
        };
        if let Some(events) = command_events {
            if !events.is_empty() {
                self.completed_checkpoint_replay_command_events
                    .push_back(events);
            }
        }
        Some(GpuTimingRecord {
            frame_id: aggregate.frame_id,
            scope_id: aggregate.scope_id,
            scope_role: aggregate.scope_role,
            total_ns,
            durations_ns: aggregate.durations_ns,
            pixels: aggregate.pixels,
            timed_passes: aggregate.timed_passes,
            dropped_passes: aggregate.dropped_passes,
            query_pool_capacity: self.slots.len().saturating_mul(2),
            query_pool_high_water: self.high_water.saturating_mul(2),
            dropped_spans: self.dropped_spans,
            disjoint_invalidated_spans: self.disjoint_invalidated_spans,
            scene_capture_ns: aggregate.scene_capture_ns,
            surface_capture_ns: aggregate.surface_capture_ns,
            replay_capture_ns: aggregate.replay_capture_ns,
            framebuffer_capture_ns: aggregate.framebuffer_capture_ns,
            framebuffer_blit_capture_ns: aggregate.framebuffer_blit_capture_ns,
            framebuffer_shader_copy_capture_ns: aggregate.framebuffer_shader_copy_capture_ns,
            checkpoint_capture_ns: aggregate.checkpoint_capture_ns,
            scene_capture_passes: aggregate.scene_capture_passes,
            surface_capture_passes: aggregate.surface_capture_passes,
            replay_capture_passes: aggregate.replay_capture_passes,
            framebuffer_capture_passes: aggregate.framebuffer_capture_passes,
            framebuffer_blit_capture_passes: aggregate.framebuffer_blit_capture_passes,
            framebuffer_shader_copy_capture_passes: aggregate
                .framebuffer_shader_copy_capture_passes,
            checkpoint_capture_passes: aggregate.checkpoint_capture_passes,
            scene_capture_pixels: aggregate.scene_capture_pixels,
            surface_capture_pixels: aggregate.surface_capture_pixels,
            replay_capture_pixels: aggregate.replay_capture_pixels,
            framebuffer_capture_pixels: aggregate.framebuffer_capture_pixels,
            framebuffer_blit_capture_pixels: aggregate.framebuffer_blit_capture_pixels,
            framebuffer_shader_copy_capture_pixels: aggregate
                .framebuffer_shader_copy_capture_pixels,
            checkpoint_capture_pixels: aggregate.checkpoint_capture_pixels,
            capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_execution_pixels),
            scene_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.scene_capture_execution_pixels),
            surface_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.surface_capture_execution_pixels),
            replay_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_execution_pixels),
            framebuffer_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.framebuffer_capture_execution_pixels),
            framebuffer_shader_copy_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| {
                    summary.framebuffer_shader_copy_capture_execution_pixels
                }),
            checkpoint_capture_execution_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_capture_execution_pixels),
            replay_capture_execution_passes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_passes),
            framebuffer_capture_execution_passes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.framebuffer_capture_passes),
            checkpoint_capture_execution_passes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_capture_passes),
            replay_capture_commands: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_commands),
            checkpoint_dependency_edges: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_dependency_edges),
            replay_capture_materialization_rects: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_materialization_rects),
            replay_capture_execution_regions: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_execution_regions),
            replay_capture_disjoint_overflows: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_disjoint_overflows),
            replay_capture_command_region_pairs: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_command_region_pairs),
            replay_capture_scene_scan_pairs: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_scene_scan_pairs),
            replay_capture_planner_commands_visited: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_planner_commands_visited),
            replay_capture_planner_commands_drawable: aggregate
                .capture_execution
                .map_or(0, |summary| {
                    summary.replay_capture_planner_commands_drawable
                }),
            replay_capture_commands_executed: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_commands_executed),
            replay_capture_draw_calls: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_draw_calls),
            replay_capture_host_cpu_ns: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_host_cpu_ns),
            replay_capture_selection_cpu_ns: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_selection_cpu_ns),
            replay_capture_visibility_cpu_ns: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_visibility_cpu_ns),
            replay_capture_draw_submit_cpu_ns: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_draw_submit_cpu_ns),
            checkpoint_cache_hits: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_hits),
            checkpoint_cache_full_refreshes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_full_refreshes),
            checkpoint_cache_zero_copy_hits: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_zero_copy_hits),
            checkpoint_cache_update_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_update_pixels),
            checkpoint_cache_domain_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_domain_pixels),
            checkpoint_cache_saved_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_saved_pixels),
            replay_capture_cache_hits: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_hits),
            replay_capture_cache_full_refreshes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_full_refreshes),
            replay_capture_cache_zero_copy_hits: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_zero_copy_hits),
            replay_capture_cache_update_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_update_pixels),
            replay_capture_cache_domain_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_domain_pixels),
            replay_capture_cache_saved_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.replay_capture_cache_saved_pixels),
            checkpoint_causal_proven_unchanged: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_causal_proven_unchanged),
            checkpoint_causal_unproven: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_causal_unproven),
            checkpoint_causal_dependency_changed: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_causal_dependency_changed),
            checkpoint_causal_scene_prefix_changed: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_causal_scene_prefix_changed),
            checkpoint_cache_entries: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_entries),
            checkpoint_cache_bytes: aggregate
                .capture_execution
                .map_or(0, |summary| summary.checkpoint_cache_bytes),
            checkpoint_cache_admission: aggregate
                .capture_execution
                .map_or(CheckpointCacheAdmissionStats::default(), |summary| {
                    summary.checkpoint_cache_admission
                }),
            capture_downsample_fusion_candidates: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_downsample_fusion_candidates),
            capture_downsample_fusion_executed: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_downsample_fusion_executed),
            capture_downsample_fusion_elided_capture_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| {
                    summary.capture_downsample_fusion_elided_capture_pixels
                }),
            capture_downsample_fusion_output_pixels: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_downsample_fusion_output_pixels),
            capture_downsample_fusion_ineligible: aggregate
                .capture_execution
                .map_or(0, |summary| summary.capture_downsample_fusion_ineligible),
            composite_scene_replay_timing_available,
            composite_scene_replay_expected_spans: composite_scene_replay.expected_spans,
            composite_scene_replay_resolved_spans: composite_scene_replay.resolved_spans,
            composite_scene_replay_gpu_ns: composite_scene_replay.gpu_ns,
            composite_scene_replay_host_cpu_ns: composite_scene_replay.host_cpu_ns,
            composite_scene_replay_scene_scan_pairs: composite_scene_replay.scene_scan_pairs,
            composite_scene_replay_commands_executed: composite_scene_replay.commands_executed,
            composite_scene_replay_draw_calls: composite_scene_replay.draw_calls,
            composite_scene_replay_texture_binds: composite_scene_replay.texture_binds,
            checkpoint_scene_replay_timing_available,
            checkpoint_scene_replay_expected_spans: checkpoint_scene_replay.expected_spans,
            checkpoint_scene_replay_resolved_spans: checkpoint_scene_replay.resolved_spans,
            checkpoint_scene_replay_gpu_ns: checkpoint_scene_replay.gpu_ns,
            checkpoint_scene_replay_host_cpu_ns: checkpoint_scene_replay.host_cpu_ns,
            checkpoint_scene_replay_scene_scan_pairs: checkpoint_scene_replay.scene_scan_pairs,
            checkpoint_scene_replay_commands_executed: checkpoint_scene_replay.commands_executed,
            checkpoint_scene_replay_draw_calls: checkpoint_scene_replay.draw_calls,
            checkpoint_scene_replay_texture_binds: checkpoint_scene_replay.texture_binds,
            checkpoint_replay_command_timing_enabled: command_timing_enabled,
            checkpoint_replay_command_timing_available: command_timing_available,
            checkpoint_replay_command_budget_limit:
                MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE,
            checkpoint_replay_command_budget_reserved: command_timing
                .map_or(0, |commands| commands.budget_reserved),
            checkpoint_replay_command_budget_exhausted: command_timing
                .is_some_and(|commands| commands.budget_exhausted),
            checkpoint_replay_command_expected_spans: command_timing
                .map_or(0, |commands| commands.expected_spans),
            checkpoint_replay_command_resolved_spans: command_timing
                .map_or(0, |commands| commands.resolved_spans),
            checkpoint_replay_command_gpu_ns: command_timing_available
                .then_some(command_timing.map_or(0, |commands| commands.gpu_ns))
                .unwrap_or(0),
            checkpoint_replay_command_host_cpu_ns: command_timing_available
                .then_some(command_timing.map_or(0, |commands| commands.host_cpu_ns))
                .unwrap_or(0),
            checkpoint_replay_command_residual_available: command_residual.is_some(),
            checkpoint_replay_command_residual_ns: command_residual.unwrap_or(0),
            max_checkpoint_replay_command: command_timing_available
                .then_some(command_timing)
                .flatten()
                .and_then(|commands| commands.max),
            graph_residual_attribution_available,
            scene_replay_attributed_ns,
            graph_residual_unattributed_ns,
            capture_execution_summary_available: aggregate.capture_execution.is_some(),
            max_capture_pass: aggregate.max_capture_pass,
            max_effect_pass: aggregate.max_effect_pass,
            max_composite_scene_replay: composite_scene_replay.max,
            max_checkpoint_scene_replay: checkpoint_scene_replay.max,
            diagnostics: aggregate.diagnostics,
            graph_gap_attribution_available,
            max_graph_gap,
        })
    }

    #[cfg(test)]
    fn invalidate_pending_for_test(&mut self) -> usize {
        self.invalidate_pending()
    }

    fn invalidate_pending(&mut self) -> usize {
        let count = self.pending.len();
        self.pending.clear();
        for state in &mut self.slots {
            if state.phase == SlotPhase::Pending {
                state.phase = SlotPhase::Free;
                state.metadata = None;
            }
        }
        self.free_slots.clear();
        for (slot, state) in self.slots.iter().enumerate() {
            if state.phase == SlotPhase::Free {
                self.free_slots.push(slot);
            }
        }
        self.aggregates.clear();
        self.completed_checkpoint_replay_command_events.clear();
        self.disjoint_invalidated_spans = self.disjoint_invalidated_spans.saturating_add(count);
        count
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CollectionAction {
    StopUnavailable,
    InvalidateDisjoint,
    ReadResults,
}

#[cfg(test)]
fn collection_action(available: bool, disjoint: bool, uses_disjoint: bool) -> CollectionAction {
    if !available {
        CollectionAction::StopUnavailable
    } else if uses_disjoint && disjoint {
        CollectionAction::InvalidateDisjoint
    } else {
        CollectionAction::ReadResults
    }
}

fn observe_disjoint(timing: &mut TimingState, disjoint: bool) -> bool {
    if disjoint {
        timing.invalidate_pending();
        true
    } else {
        false
    }
}

#[derive(Clone, Copy)]
enum TimestampPath {
    ExtDisjoint(QueryTargetFunction),
    DesktopCore(QueryTargetFunction),
}

impl TimestampPath {
    fn uses_disjoint(self) -> bool {
        match self {
            Self::ExtDisjoint(query_target) => {
                query_target.target == GL_TIMESTAMP_EXT
                    && query_target.pname == GL_QUERY_COUNTER_BITS_EXT
            }
            Self::DesktopCore(query_target) => {
                debug_assert_eq!(query_target.target, glow::TIMESTAMP);
                false
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TimestampQueryPath {
    Ext,
    Core,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TimestampCapabilityInfo {
    embedded: bool,
    major: u32,
    minor: u32,
    has_ext: bool,
    has_arb: bool,
}

type GetQueryiv = unsafe extern "system" fn(u32, u32, *mut i32);

const GL_TIMESTAMP_EXT: u32 = 0x8e28;
const GL_QUERY_COUNTER_BITS_EXT: u32 = 0x8864;

#[cfg(test)]
unsafe extern "system" fn test_queryiv(_target: u32, _pname: u32, _params: *mut i32) {}

#[derive(Clone, Copy)]
struct QueryTargetFunction {
    function: GetQueryiv,
    target: u32,
    pname: u32,
}

#[derive(Clone, Copy, Default)]
struct QueryTargetFunctions {
    core: Option<QueryTargetFunction>,
    ext: Option<QueryTargetFunction>,
}

impl QueryTargetFunctions {
    fn load_with(mut load: impl FnMut(&str) -> Option<*const c_void>) -> Self {
        Self {
            core: load_queryiv(&mut load, "glGetQueryiv").map(|function| QueryTargetFunction {
                function,
                target: glow::TIMESTAMP,
                pname: glow::QUERY_COUNTER_BITS,
            }),
            ext: load_queryiv(&mut load, "glGetQueryivEXT").map(|function| QueryTargetFunction {
                function,
                target: GL_TIMESTAMP_EXT,
                pname: GL_QUERY_COUNTER_BITS_EXT,
            }),
        }
    }

    fn function_for(self, path: TimestampQueryPath) -> Option<QueryTargetFunction> {
        match path {
            TimestampQueryPath::Core => self.core,
            TimestampQueryPath::Ext => self.ext,
        }
    }

    fn counter_bits(self, path: TimestampQueryPath) -> Result<i32, &'static str> {
        let Some(queryiv) = self.function_for(path) else {
            return Err("timestamp-query-counter-function-unavailable");
        };
        let mut counter_bits = 0;
        // SAFETY: the pointer was loaded by its exact EGL symbol name and the
        // arguments use the target/pname pair specified by the selected path.
        unsafe { (queryiv.function)(queryiv.target, queryiv.pname, &mut counter_bits) };
        Ok(counter_bits)
    }
}

fn load_queryiv(
    load: &mut impl FnMut(&str) -> Option<*const c_void>,
    name: &str,
) -> Option<GetQueryiv> {
    let symbol = load(name).filter(|symbol| !symbol.is_null())?;
    // SAFETY: the EGL proc-address loader returned the address for this exact
    // GL entry point, whose ABI and signature are fixed by GLES/OpenGL.
    Some(unsafe { std::mem::transmute::<*const c_void, GetQueryiv>(symbol) })
}

fn select_timestamp_path(
    info: TimestampCapabilityInfo,
    functions: QueryTargetFunctions,
) -> Result<TimestampQueryPath, &'static str> {
    let desktop_core_or_arb =
        !info.embedded && (info.major > 3 || (info.major == 3 && info.minor >= 3) || info.has_arb);
    let path = if desktop_core_or_arb && functions.core.is_some() {
        TimestampQueryPath::Core
    } else if info.has_ext && functions.ext.is_some() {
        TimestampQueryPath::Ext
    } else if desktop_core_or_arb || info.has_ext {
        return Err("timestamp-query-counter-function-unavailable");
    } else {
        return Err("timestamp-query-unavailable");
    };
    if functions.counter_bits(path)? <= 0 {
        return Err("timestamp-query-counter-unavailable");
    }
    Ok(path)
}

#[derive(Clone, Copy, Debug)]
struct QueryPair {
    start: glow::Query,
    end: glow::Query,
}

struct ActiveProfiler {
    path: TimestampPath,
    queries: Vec<QueryPair>,
    timing: TimingState,
    stall_diagnostics_enabled: bool,
    gpu_memory_info_available: bool,
    gpu_memory_info: GpuMemoryInfoTracker,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PassTimingSpan {
    token: SpanToken,
    host_start: Option<Instant>,
    begin_query_submit_host_ns: u64,
}

impl PassTimingSpan {
    pub(crate) const fn host_timing_enabled(self) -> bool {
        self.host_start.is_some()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SceneReplayTimingSpan {
    token: SpanToken,
}

pub(crate) type CompositeSceneReplayTimingSpan = SceneReplayTimingSpan;
pub(crate) type CheckpointSceneReplayTimingSpan = SceneReplayTimingSpan;

fn timestamp_path(
    gl: &glow::Context,
    functions: QueryTargetFunctions,
) -> Result<TimestampPath, &'static str> {
    let path = select_timestamp_path(timestamp_capability_info(gl), functions)?;
    let query_target = functions
        .function_for(path)
        .ok_or("timestamp-query-counter-function-unavailable")?;
    Ok(match path {
        TimestampQueryPath::Ext => TimestampPath::ExtDisjoint(query_target),
        TimestampQueryPath::Core => TimestampPath::DesktopCore(query_target),
    })
}

fn timestamp_capability_info(gl: &glow::Context) -> TimestampCapabilityInfo {
    let extensions = gl.supported_extensions();
    let version = gl.version();
    TimestampCapabilityInfo {
        embedded: version.is_embedded,
        major: version.major,
        minor: version.minor,
        has_ext: extensions.contains("GL_EXT_disjoint_timer_query"),
        has_arb: extensions.contains("GL_ARB_timer_query"),
    }
}

fn gpu_disjoint(gl: &glow::Context) -> bool {
    unsafe { gl.get_parameter_i32(GPU_DISJOINT_EXT) != 0 }
}

fn delete_query_pairs(gl: &glow::Context, queries: &mut Vec<QueryPair>) {
    for pair in queries.drain(..) {
        unsafe {
            gl.delete_query(pair.start);
            gl.delete_query(pair.end);
        }
        for _ in 0..2 {
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::QueryObject,
                None,
            );
        }
    }
}

fn create_query_pairs(gl: &glow::Context, span_capacity: usize) -> Result<Vec<QueryPair>, ()> {
    let query_capacity = query_object_capacity(span_capacity).ok_or(())?;
    let mut queries = Vec::with_capacity(query_capacity / 2);
    for _ in 0..span_capacity {
        let start = match unsafe { gl.create_query() } {
            Ok(start) => start,
            Err(_) => {
                delete_query_pairs(gl, &mut queries);
                return Err(());
            }
        };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::QueryObject,
            None,
        );
        let end = match unsafe { gl.create_query() } {
            Ok(end) => end,
            Err(_) => {
                unsafe { gl.delete_query(start) };
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::QueryObject,
                    None,
                );
                delete_query_pairs(gl, &mut queries);
                return Err(());
            }
        };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::QueryObject,
            None,
        );
        queries.push(QueryPair { start, end });
    }
    Ok(queries)
}

// Separate, tiny frame-level pool; reuse the tested timestamp capability
// path. Do not run alongside the diagnostic profiler, which also consumes
// the driver's disjoint status.
pub(in crate::egl_renderer) struct RepaintGpuTimer {
    queries: Vec<QueryPair>,
    pending: [Option<super::super::repaint_feedback::RepaintGpuSample>; 4],
    path: Option<TimestampPath>,
    epoch: u64,
    pub(in crate::egl_renderer) feedback: super::super::repaint_feedback::RepaintFeedback,
}

impl RepaintGpuTimer {
    pub(in crate::egl_renderer) fn new(
        gl: &glow::Context,
        enabled: bool,
        load: impl FnMut(&str) -> Option<*const c_void>,
    ) -> Self {
        let path = if enabled && !ProfilerConfig::from_environment().gpu_timing_enabled {
            timestamp_path(gl, QueryTargetFunctions::load_with(load)).ok()
        } else {
            None
        };
        let queries = if path.is_some() {
            create_query_pairs(gl, 4).unwrap_or_default()
        } else {
            Vec::new()
        };
        Self {
            queries,
            pending: [None; 4],
            path,
            epoch: 0,
            feedback: Default::default(),
        }
    }
    pub(in crate::egl_renderer) fn active(&self) -> bool {
        !self.queries.is_empty()
    }
    pub(in crate::egl_renderer) fn epoch(&self) -> u64 {
        self.epoch
    }
    pub(in crate::egl_renderer) fn invalidate(&mut self) {
        // Retire metadata without prematurely reusing outstanding queries.
        for sample in self.pending.iter_mut().flatten() {
            sample.ns = u64::MAX;
        }
        self.feedback.clear();
    }

    pub(in crate::egl_renderer) fn collect(&mut self, gl: &glow::Context) {
        if !self.active() {
            return;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch % 4 != 0 || self.pending.iter().all(Option::is_none) {
            return;
        }
        let uses_disjoint = self.path.is_some_and(TimestampPath::uses_disjoint);
        if uses_disjoint && gpu_disjoint(gl) {
            self.invalidate();
        }
        let mut ready = [None; 4];
        for (i, slot) in self.pending.iter_mut().enumerate() {
            let Some(mut sample) = *slot else { continue };
            let pair = self.queries[i];
            if unsafe { gl.get_query_parameter_u32(pair.end, glow::QUERY_RESULT_AVAILABLE) } == 0
                || unsafe { gl.get_query_parameter_u32(pair.start, glow::QUERY_RESULT_AVAILABLE) }
                    == 0
            {
                continue;
            }
            *slot = None;
            if sample.ns == u64::MAX {
                continue;
            }
            let start = unsafe { gl.get_query_parameter_u64(pair.start, glow::QUERY_RESULT) };
            let end = unsafe { gl.get_query_parameter_u64(pair.end, glow::QUERY_RESULT) };
            if let Some(ns) = end.checked_sub(start) {
                sample.ns = ns;
                ready[i] = Some(sample);
            }
        }
        // The status can change while polling. Do not publish samples until
        // the entire read batch has passed the final disjoint check.
        if uses_disjoint && gpu_disjoint(gl) {
            self.invalidate();
            return;
        }
        for sample in ready.into_iter().flatten() {
            self.feedback.observe(sample, self.epoch);
        }
    }
    pub(in crate::egl_renderer) fn begin(&mut self, gl: &glow::Context) -> Option<usize> {
        if !self.active() || self.epoch % 8 != 0 {
            return None;
        }
        if self.path.is_some_and(TimestampPath::uses_disjoint) && gpu_disjoint(gl) {
            self.invalidate();
        }
        let slot = self.pending.iter().position(Option::is_none)?;
        unsafe { gl.query_counter(self.queries[slot].start, glow::TIMESTAMP) };
        Some(slot)
    }
    pub(in crate::egl_renderer) fn end(
        &mut self,
        gl: &glow::Context,
        slot: Option<usize>,
        mut sample: super::super::repaint_feedback::RepaintGpuSample,
        valid: bool,
    ) {
        let Some(slot) = slot else {
            return;
        };
        unsafe { gl.query_counter(self.queries[slot].end, glow::TIMESTAMP) };
        if !valid {
            sample.ns = u64::MAX;
        }
        self.pending[slot] = Some(sample);
    }
    pub(in crate::egl_renderer) fn destroy(&mut self, gl: &glow::Context) {
        delete_query_pairs(gl, &mut self.queries);
        self.pending = [None; 4];
        self.feedback.clear();
    }
}

pub(crate) struct EffectGpuProfiler {
    state: ProfilerState,
}

#[allow(clippy::large_enum_variant)]
enum ProfilerState {
    Disabled,
    Unsupported,
    Active(ActiveProfiler),
}

fn max_capture_replay_detail_available(record: &GpuTimingRecord) -> bool {
    record.max_capture_pass.is_some_and(|pass| {
        pass.mode == CaptureTimingMode::Replay && pass.replay_execution.is_some()
    })
}

const fn render_pass_kind_name(kind: RenderPassKind) -> &'static str {
    match kind {
        RenderPassKind::SceneCapture => "scene",
        RenderPassKind::SurfaceCapture => "surface",
        RenderPassKind::NormalizeInput => "normalize",
        RenderPassKind::DualKawaseDownsample => "kawase_down",
        RenderPassKind::DualKawaseUpsample => "kawase_up",
        RenderPassKind::Fragment => "fragment",
        RenderPassKind::Blend => "blend",
        RenderPassKind::Mask => "mask",
        RenderPassKind::Composite => "composite",
        RenderPassKind::OutputPostProcess => "postprocess",
    }
}

fn format_checkpoint_replay_command_event(event: CheckpointReplayCommandGpuTimingEvent) -> String {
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

fn format_gpu_timing_line(record: &GpuTimingRecord) -> String {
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

impl EffectGpuProfiler {
    pub(crate) fn new(
        gl: &glow::Context,
        load_with: impl FnMut(&str) -> Option<*const c_void>,
    ) -> Self {
        let config = ProfilerConfig::from_environment();
        if !config.gpu_timing_enabled {
            return Self {
                state: ProfilerState::Disabled,
            };
        }
        let functions = QueryTargetFunctions::load_with(load_with);
        let path = match timestamp_path(gl, functions) {
            Ok(path) => path,
            Err(reason) => {
                eprintln!("typhon effect: event=effect_gpu_timing_unsupported reason={reason}");
                return Self {
                    state: ProfilerState::Unsupported,
                };
            }
        };
        let gpu_memory_info_available =
            discover_gpu_memory_info_support(config.stall_diagnostics_enabled, || {
                gl.supported_extensions()
                    .contains(GPU_MEMORY_INFO_EXTENSION)
            });
        let span_capacity = config.span_pool_capacity();
        let queries = match create_query_pairs(gl, span_capacity) {
            Ok(queries) => queries,
            Err(()) => {
                eprintln!(
                    "typhon effect: event=effect_gpu_timing_unsupported reason=query-pool-create-failed"
                );
                return Self {
                    state: ProfilerState::Unsupported,
                };
            }
        };
        Self {
            state: ProfilerState::Active(ActiveProfiler {
                path,
                queries,
                timing: TimingState::active(span_capacity),
                stall_diagnostics_enabled: config.stall_diagnostics_enabled,
                gpu_memory_info_available,
                gpu_memory_info: GpuMemoryInfoTracker::default(),
            }),
        }
    }

    pub(crate) fn cache_telemetry_enabled(&self) -> bool {
        #[cfg(test)]
        {
            return true;
        }
        #[cfg(not(test))]
        matches!(&self.state, ProfilerState::Active(_))
    }

    pub(crate) fn stall_diagnostics_enabled(&self) -> bool {
        match &self.state {
            ProfilerState::Active(active) => active.stall_diagnostics_enabled,
            ProfilerState::Disabled | ProfilerState::Unsupported => false,
        }
    }

    pub(crate) fn collect(&mut self, gl: &glow::Context, trace: &EffectExecutionTrace) {
        let ProfilerState::Active(active) = &mut self.state else {
            return;
        };
        let queries = &active.queries;
        let uses_disjoint = active.path.uses_disjoint();
        let (_, stopped_for_disjoint) = active.timing.collect_ready_with(
            active.timing.query_slots(),
            |pending| {
                let pair = queries[pending.token.slot];
                let available =
                    unsafe { gl.get_query_parameter_u32(pair.end, glow::QUERY_RESULT_AVAILABLE) }
                        != 0;
                if !available {
                    return QueryResolution::Unavailable;
                }
                if uses_disjoint && gpu_disjoint(gl) {
                    return QueryResolution::Disjoint;
                }
                let start_ns =
                    unsafe { gl.get_query_parameter_u64(pair.start, glow::QUERY_RESULT) };
                let end_ns = unsafe { gl.get_query_parameter_u64(pair.end, glow::QUERY_RESULT) };
                QueryResolution::Ready((start_ns, end_ns))
            },
            |record| eprintln!("typhon effect: {}", format_gpu_timing_line(record)),
        );
        if stopped_for_disjoint {
            observe_disjoint(&mut active.timing, true);
            return;
        }
        for event in active.timing.drain_capture_gpu_timing_events() {
            trace.capture_gpu_timing(
                event.frame_id,
                event.pass_id,
                event.instance_id,
                event.kind,
                event.mode.as_str(),
                event.checkpoint_count,
                event.pixels,
                event.duration_ns,
            );
        }
        for scope_events in active.timing.drain_checkpoint_replay_command_events() {
            for event in scope_events {
                eprintln!(
                    "typhon effect: {}",
                    format_checkpoint_replay_command_event(event)
                );
            }
        }
    }

    pub(crate) fn begin_graph(
        &mut self,
        gl: &glow::Context,
        frame_id: Option<u64>,
    ) -> Option<GraphTimingScope> {
        self.begin_scope_with_role(gl, frame_id, TimingScopeRole::EffectGraph)
    }

    pub(crate) fn begin_precomputed_build(
        &mut self,
        gl: &glow::Context,
        frame_id: Option<u64>,
    ) -> Option<GraphTimingScope> {
        self.begin_scope_with_role(gl, frame_id, TimingScopeRole::PrecomputedBuild)
    }

    fn begin_scope_with_role(
        &mut self,
        gl: &glow::Context,
        frame_id: Option<u64>,
        role: TimingScopeRole,
    ) -> Option<GraphTimingScope> {
        let ProfilerState::Active(active) = &mut self.state else {
            return None;
        };
        if active.path.uses_disjoint() && observe_disjoint(&mut active.timing, gpu_disjoint(gl)) {
            return None;
        }
        let mut scope = active.timing.begin_scope_with_role(frame_id, role)?;
        active
            .timing
            .set_stall_diagnostics_enabled(scope, active.stall_diagnostics_enabled);
        if active.stall_diagnostics_enabled {
            let sample = active
                .gpu_memory_info
                .sample(active.gpu_memory_info_available, |pname| unsafe {
                    gl.get_parameter_i32(pname)
                });
            active.timing.attach_gpu_memory_sample(scope, sample);
        }
        let query = active.queries[scope.total.slot].start;
        if active.stall_diagnostics_enabled {
            scope.host_start = Some(Instant::now());
        }
        unsafe { gl.query_counter(query, glow::TIMESTAMP) };
        Some(scope)
    }

    pub(crate) fn end_graph(
        &mut self,
        gl: &glow::Context,
        scope: Option<GraphTimingScope>,
    ) -> bool {
        let Some(scope) = scope else {
            return false;
        };
        let ProfilerState::Active(active) = &mut self.state else {
            return false;
        };
        if !active.timing.finish(scope.total) {
            return false;
        }
        let query = active.queries[scope.total.slot].end;
        unsafe { gl.query_counter(query, glow::TIMESTAMP) };
        active
            .timing
            .attach_graph_host_cpu_ns(scope, elapsed_ns(scope.host_start));
        true
    }

    pub(crate) fn attach_capture_execution_summary(
        &mut self,
        scope: Option<GraphTimingScope>,
        summary: CaptureExecutionTimingSummary,
    ) -> bool {
        let Some(scope) = scope else {
            return false;
        };
        let ProfilerState::Active(active) = &mut self.state else {
            return false;
        };
        active
            .timing
            .attach_capture_execution_summary(scope, summary)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_pass(
        &mut self,
        gl: &glow::Context,
        scope: GraphTimingScope,
        pass_id: u64,
        instance_id: u64,
        kind: RenderPassKind,
        work: PassTimingWork,
        capture: Option<CaptureTimingMetadata>,
    ) -> Option<PassTimingSpan> {
        let ProfilerState::Active(active) = &mut self.state else {
            return None;
        };
        let metadata = TimingSpanMetadata {
            scope_id: scope.scope_id,
            frame_id: scope.frame_id,
            pass_id: Some(pass_id),
            instance_id: Some(instance_id),
            purpose: TimingSpanPurpose::Pass,
            kind: Some(kind),
            work,
            capture,
            replay_execution: None,
            host_timing: None,
            scene_replay: None,
            scene_replay_execution: None,
            checkpoint_command: None,
        };
        let token = active.timing.begin_pass(scope, metadata)?;
        let query = active.queries[token.slot].start;
        let host_start = active.stall_diagnostics_enabled.then(Instant::now);
        unsafe { gl.query_counter(query, glow::TIMESTAMP) };
        Some(PassTimingSpan {
            token,
            host_start,
            begin_query_submit_host_ns: elapsed_ns(host_start),
        })
    }

    pub(crate) fn end_pass(
        &mut self,
        gl: &glow::Context,
        span: Option<PassTimingSpan>,
        replay_execution: Option<ReplayCaptureExecutionDetail>,
        execute_host_ns: u64,
    ) {
        let Some(span) = span else {
            return;
        };
        let ProfilerState::Active(active) = &mut self.state else {
            return;
        };
        if !active.timing.is_open(span.token) {
            return;
        }
        let query = active.queries[span.token.slot].end;
        let end_query_start = span.host_start.map(|_| Instant::now());
        unsafe { gl.query_counter(query, glow::TIMESTAMP) };
        let end_query_submit_host_ns = elapsed_ns(end_query_start);
        let total_host_ns = elapsed_ns(span.host_start);
        if active.timing.finish(span.token) {
            if span.host_start.is_some() {
                active.timing.attach_pass_host_timing(
                    span.token,
                    EffectPassHostTiming {
                        total_host_ns,
                        execute_host_ns,
                        begin_query_submit_host_ns: span.begin_query_submit_host_ns,
                        end_query_submit_host_ns,
                    },
                );
            }
            active
                .timing
                .attach_replay_execution_detail(span.token, replay_execution);
        }
    }

    pub(crate) fn begin_precomputed_stage(
        &mut self,
        gl: &glow::Context,
        scope: GraphTimingScope,
        stage_index: usize,
        kind: RenderPassKind,
        work: PassTimingWork,
        capture: Option<CaptureTimingMetadata>,
    ) -> Option<PassTimingSpan> {
        self.begin_pass(
            gl,
            scope,
            u64::try_from(stage_index).ok()?.saturating_add(1),
            FRAME_SHARED_TIMING_INSTANCE_ID,
            kind,
            work,
            capture,
        )
    }

    pub(crate) fn begin_composite_scene_replay(
        &mut self,
        gl: &glow::Context,
        scope: GraphTimingScope,
        owner_pass_id: u64,
        owner_instance_id: u64,
        work: CompositeSceneReplayWork,
    ) -> Option<CompositeSceneReplayTimingSpan> {
        self.begin_scene_replay(
            gl,
            scope,
            owner_pass_id,
            owner_instance_id,
            SceneReplayTimingReason::CompositeAdvance,
            RenderPassKind::Composite,
            0,
            work,
        )
    }

    pub(crate) fn begin_checkpoint_scene_replay(
        &mut self,
        gl: &glow::Context,
        scope: GraphTimingScope,
        owner_pass_id: u64,
        owner_instance_id: u64,
        owner_kind: RenderPassKind,
        checkpoint_count: usize,
        work: SceneReplayWork,
    ) -> Option<CheckpointSceneReplayTimingSpan> {
        self.begin_scene_replay(
            gl,
            scope,
            owner_pass_id,
            owner_instance_id,
            SceneReplayTimingReason::CheckpointDependency,
            owner_kind,
            checkpoint_count,
            work,
        )
    }

    pub(crate) fn reserve_checkpoint_replay_command_attribution(
        &mut self,
        scope: GraphTimingScope,
        parent: CheckpointSceneReplayTimingSpan,
        owner_pass_id: u64,
        owner_instance_id: u64,
        owner_kind: RenderPassKind,
        checkpoint_count: usize,
        command_count: usize,
    ) -> Option<CheckpointReplayCommandTimingContext> {
        let ProfilerState::Active(active) = &mut self.state else {
            return None;
        };
        if !active.stall_diagnostics_enabled
            || !active
                .timing
                .reserve_checkpoint_replay_command_budget(scope, command_count)
        {
            return None;
        }
        Some(CheckpointReplayCommandTimingContext {
            scope,
            parent,
            owner_pass_id,
            owner_instance_id,
            owner_kind,
            checkpoint_count,
            reserved_command_count: command_count,
            opened_command_count: 0,
        })
    }

    pub(crate) fn invalidate_checkpoint_replay_command_attribution(
        &mut self,
        scope: GraphTimingScope,
    ) {
        if let ProfilerState::Active(active) = &mut self.state {
            active
                .timing
                .invalidate_checkpoint_replay_command_attribution(scope.scope_id, false);
        }
    }

    pub(crate) fn begin_checkpoint_replay_command(
        &mut self,
        gl: &glow::Context,
        context: &mut CheckpointReplayCommandTimingContext,
        metadata: CheckpointReplayCommandTimingMetadata,
    ) -> Option<CheckpointReplayCommandTimingSpan> {
        let ProfilerState::Active(active) = &mut self.state else {
            return None;
        };
        let token = active
            .timing
            .begin_checkpoint_replay_command(context, metadata)?;
        let host_start = active.stall_diagnostics_enabled.then(Instant::now);
        unsafe { gl.query_counter(active.queries[token.slot].start, glow::TIMESTAMP) };
        let begin_query_submit_host_cpu_ns = elapsed_ns(host_start);
        let execute_host_start = active.stall_diagnostics_enabled.then(Instant::now);
        Some(CheckpointReplayCommandTimingSpan {
            token,
            host_start,
            execute_host_start,
            begin_query_submit_host_cpu_ns,
        })
    }

    pub(crate) fn end_checkpoint_replay_command(
        &mut self,
        gl: &glow::Context,
        span: CheckpointReplayCommandTimingSpan,
        draw_calls: usize,
    ) {
        let ProfilerState::Active(active) = &mut self.state else {
            return;
        };
        if !active.timing.is_open(span.token) {
            return;
        }
        let execute_host_cpu_ns = elapsed_ns(span.execute_host_start);
        let end_query_start = span.host_start.map(|_| Instant::now());
        unsafe { gl.query_counter(active.queries[span.token.slot].end, glow::TIMESTAMP) };
        let end_query_submit_host_cpu_ns = elapsed_ns(end_query_start);
        let total_host_cpu_ns = elapsed_ns(span.host_start);
        if active.timing.finish(span.token) {
            active
                .timing
                .attach_checkpoint_replay_command_execution_detail(
                    span.token,
                    draw_calls,
                    CheckpointReplayCommandHostTiming {
                        total_host_cpu_ns,
                        execute_host_cpu_ns,
                        begin_query_submit_host_cpu_ns: span.begin_query_submit_host_cpu_ns,
                        end_query_submit_host_cpu_ns,
                    },
                );
        }
    }

    fn begin_scene_replay(
        &mut self,
        gl: &glow::Context,
        scope: GraphTimingScope,
        owner_pass_id: u64,
        owner_instance_id: u64,
        reason: SceneReplayTimingReason,
        owner_kind: RenderPassKind,
        checkpoint_count: usize,
        work: SceneReplayWork,
    ) -> Option<SceneReplayTimingSpan> {
        let ProfilerState::Active(active) = &mut self.state else {
            return None;
        };
        let token = match reason {
            SceneReplayTimingReason::CompositeAdvance => active
                .timing
                .begin_composite_scene_replay(scope, owner_pass_id, owner_instance_id, work),
            SceneReplayTimingReason::CheckpointDependency => {
                active.timing.begin_checkpoint_scene_replay(
                    scope,
                    owner_pass_id,
                    owner_instance_id,
                    owner_kind,
                    checkpoint_count,
                    work,
                )
            }
        }?;
        let query = active.queries[token.slot].start;
        unsafe { gl.query_counter(query, glow::TIMESTAMP) };
        Some(SceneReplayTimingSpan { token })
    }

    pub(crate) fn end_composite_scene_replay(
        &mut self,
        gl: &glow::Context,
        span: CompositeSceneReplayTimingSpan,
    ) -> bool {
        self.end_scene_replay(gl, span)
    }

    pub(crate) fn end_checkpoint_scene_replay(
        &mut self,
        gl: &glow::Context,
        span: CheckpointSceneReplayTimingSpan,
    ) -> bool {
        self.end_scene_replay(gl, span)
    }

    fn end_scene_replay(&mut self, gl: &glow::Context, span: SceneReplayTimingSpan) -> bool {
        let ProfilerState::Active(active) = &mut self.state else {
            return false;
        };
        if !active.timing.finish(span.token) {
            return false;
        }
        let query = active.queries[span.token.slot].end;
        unsafe { gl.query_counter(query, glow::TIMESTAMP) };
        true
    }

    pub(crate) fn attach_composite_scene_replay_execution_detail(
        &mut self,
        span: CompositeSceneReplayTimingSpan,
        detail: CompositeSceneReplayExecutionDetail,
    ) -> bool {
        self.attach_scene_replay_execution_detail(
            span.token,
            SceneReplayTimingReason::CompositeAdvance,
            detail,
        )
    }

    pub(crate) fn attach_checkpoint_scene_replay_execution_detail(
        &mut self,
        span: CheckpointSceneReplayTimingSpan,
        detail: SceneReplayExecutionDetail,
    ) -> bool {
        self.attach_scene_replay_execution_detail(
            span.token,
            SceneReplayTimingReason::CheckpointDependency,
            detail,
        )
    }

    fn attach_scene_replay_execution_detail(
        &mut self,
        token: SpanToken,
        reason: SceneReplayTimingReason,
        detail: SceneReplayExecutionDetail,
    ) -> bool {
        let ProfilerState::Active(active) = &mut self.state else {
            return false;
        };
        match reason {
            SceneReplayTimingReason::CompositeAdvance => active
                .timing
                .attach_composite_scene_replay_execution_detail(token, Some(detail)),
            SceneReplayTimingReason::CheckpointDependency => active
                .timing
                .attach_checkpoint_scene_replay_execution_detail(token, Some(detail)),
        }
    }

    pub(crate) fn destroy(&mut self, gl: &glow::Context) {
        let state = std::mem::replace(&mut self.state, ProfilerState::Disabled);
        if let ProfilerState::Active(mut active) = state {
            delete_query_pairs(gl, &mut active.queries);
        }
    }
}

#[cfg(test)]
impl EffectGpuProfiler {
    fn active_for_test(capacity: usize) -> Self {
        Self {
            state: ProfilerState::Active(ActiveProfiler {
                path: TimestampPath::DesktopCore(QueryTargetFunction {
                    function: test_queryiv,
                    target: glow::TIMESTAMP,
                    pname: glow::QUERY_COUNTER_BITS,
                }),
                queries: Vec::new(),
                timing: TimingState::active_for_test(capacity),
                stall_diagnostics_enabled: false,
                gpu_memory_info_available: false,
                gpu_memory_info: GpuMemoryInfoTracker::default(),
            }),
        }
    }

    fn unsupported_for_test(_reason: &'static str) -> Self {
        Self {
            state: ProfilerState::Unsupported,
        }
    }

    fn state_kind(&self) -> ProfilerStateKind {
        match &self.state {
            ProfilerState::Disabled => ProfilerStateKind::Disabled,
            ProfilerState::Unsupported => ProfilerStateKind::Unsupported,
            ProfilerState::Active(_) => ProfilerStateKind::Active,
        }
    }

    fn pending_span_count_for_test(&self) -> usize {
        match &self.state {
            ProfilerState::Active(active) => active.timing.pending.len(),
            ProfilerState::Disabled | ProfilerState::Unsupported => 0,
        }
    }

    fn allocated_query_count_for_test(&self) -> usize {
        match &self.state {
            ProfilerState::Active(active) => active.timing.query_slots().saturating_mul(2),
            ProfilerState::Disabled | ProfilerState::Unsupported => 0,
        }
    }

    fn destroy_for_test(&mut self) -> usize {
        let state = std::mem::replace(&mut self.state, ProfilerState::Disabled);
        match state {
            ProfilerState::Active(active) => active.timing.query_slots().saturating_mul(2),
            ProfilerState::Disabled | ProfilerState::Unsupported => 0,
        }
    }
}

#[cfg(test)]
pub(crate) use tests::ProfilerEnvGuard;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::{
        Mutex, MutexGuard,
        atomic::{AtomicI32, AtomicUsize, Ordering},
    };

    use super::*;
    use oblivion_one::effects::RenderPassKind;

    static CORE_QUERYIV_CALLS: AtomicUsize = AtomicUsize::new(0);
    static CORE_QUERYIV_TARGET: AtomicI32 = AtomicI32::new(0);
    static CORE_QUERYIV_PNAME: AtomicI32 = AtomicI32::new(0);
    static EXT_QUERYIV_CALLS: AtomicUsize = AtomicUsize::new(0);
    static EXT_QUERYIV_TARGET: AtomicI32 = AtomicI32::new(0);
    static EXT_QUERYIV_PNAME: AtomicI32 = AtomicI32::new(0);
    static TEST_GL_QUERY_NAME: AtomicUsize = AtomicUsize::new(0);
    static QUERYIV_TEST_LOCK: Mutex<()> = Mutex::new(());
    static PROFILER_ENV_TEST_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) struct ProfilerEnvGuard {
        _lock: MutexGuard<'static, ()>,
        timing: Option<std::ffi::OsString>,
        diagnostics: Option<std::ffi::OsString>,
    }

    impl ProfilerEnvGuard {
        pub(crate) fn new() -> Self {
            let lock = PROFILER_ENV_TEST_LOCK.lock().unwrap();
            Self {
                _lock: lock,
                timing: std::env::var_os(GPU_TIMING_ENV),
                diagnostics: std::env::var_os(GPU_STALL_DIAGNOSTICS_ENV),
            }
        }

        pub(crate) fn set(&self, timing: Option<&str>, diagnostics: Option<&str>) {
            // SAFETY: profiler environment tests serialize mutations with PROFILER_ENV_TEST_LOCK.
            unsafe {
                match timing {
                    Some(value) => std::env::set_var(GPU_TIMING_ENV, value),
                    None => std::env::remove_var(GPU_TIMING_ENV),
                }
                match diagnostics {
                    Some(value) => std::env::set_var(GPU_STALL_DIAGNOSTICS_ENV, value),
                    None => std::env::remove_var(GPU_STALL_DIAGNOSTICS_ENV),
                }
            }
        }
    }

    impl Drop for ProfilerEnvGuard {
        fn drop(&mut self) {
            // SAFETY: profiler environment tests serialize mutations with PROFILER_ENV_TEST_LOCK.
            unsafe {
                match &self.timing {
                    Some(value) => std::env::set_var(GPU_TIMING_ENV, value),
                    None => std::env::remove_var(GPU_TIMING_ENV),
                }
                match &self.diagnostics {
                    Some(value) => std::env::set_var(GPU_STALL_DIAGNOSTICS_ENV, value),
                    None => std::env::remove_var(GPU_STALL_DIAGNOSTICS_ENV),
                }
            }
        }
    }

    unsafe extern "system" fn test_gl_get_string(name: u32) -> *const u8 {
        match name {
            glow::VERSION => c"2.1".as_ptr().cast(),
            glow::EXTENSIONS => c"GL_ARB_timer_query".as_ptr().cast(),
            _ => c"".as_ptr().cast(),
        }
    }

    unsafe extern "system" fn test_gl_gen_queries(count: i32, query_ids: *mut u32) {
        for offset in 0..count.max(0) as usize {
            let name = TEST_GL_QUERY_NAME
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1) as u32;
            unsafe { *query_ids.add(offset) = name };
        }
    }

    fn test_gl_context() -> glow::Context {
        // SAFETY: this minimal loader supplies the version-2.1 string queries and query-name
        // allocation used by profiler tests; no other function is called by these test paths.
        unsafe {
            glow::Context::from_loader_function(|name| {
                if name == "glGetString" {
                    test_gl_get_string as *const () as *const std::ffi::c_void
                } else if name == "glGenQueries" {
                    test_gl_gen_queries as *const () as *const std::ffi::c_void
                } else {
                    std::ptr::null()
                }
            })
        }
    }

    unsafe extern "system" fn fake_core_get_queryiv(target: u32, pname: u32, params: *mut i32) {
        CORE_QUERYIV_CALLS.fetch_add(1, Ordering::Relaxed);
        CORE_QUERYIV_TARGET.store(target as i32, Ordering::Relaxed);
        CORE_QUERYIV_PNAME.store(pname as i32, Ordering::Relaxed);
        unsafe { *params = 64 };
    }

    unsafe extern "system" fn fake_ext_get_queryiv(target: u32, pname: u32, params: *mut i32) {
        EXT_QUERYIV_CALLS.fetch_add(1, Ordering::Relaxed);
        EXT_QUERYIV_TARGET.store(target as i32, Ordering::Relaxed);
        EXT_QUERYIV_PNAME.store(pname as i32, Ordering::Relaxed);
        unsafe { *params = 64 };
    }

    fn reset_queryiv_calls() {
        CORE_QUERYIV_CALLS.store(0, Ordering::Relaxed);
        CORE_QUERYIV_TARGET.store(0, Ordering::Relaxed);
        CORE_QUERYIV_PNAME.store(0, Ordering::Relaxed);
        EXT_QUERYIV_CALLS.store(0, Ordering::Relaxed);
        EXT_QUERYIV_TARGET.store(0, Ordering::Relaxed);
        EXT_QUERYIV_PNAME.store(0, Ordering::Relaxed);
    }

    fn capture_metadata(mode: CaptureTimingMode, checkpoint_count: usize) -> CaptureTimingMetadata {
        CaptureTimingMetadata {
            mode,
            checkpoint_count,
        }
    }

    fn replay_detail(seed: usize) -> ReplayCaptureExecutionDetail {
        ReplayCaptureExecutionDetail {
            execution_pixels: seed as u64,
            materialization_rects: seed,
            execution_regions: seed.saturating_add(1),
            disjoint_overflowed: seed % 2 == 1,
            candidate_commands: seed.saturating_add(2),
            command_region_pairs: seed.saturating_add(3),
            scene_commands_total: seed.saturating_add(4),
            scene_scan_pairs: seed.saturating_add(5),
            planner_commands_visited: seed.saturating_add(6),
            planner_commands_drawable: seed.saturating_add(7),
            commands_considered: seed.saturating_add(8),
            commands_executed: seed.saturating_add(9),
            draw_calls: seed.saturating_add(10),
            host_cpu_ns: seed as u64 + 11,
            selection_cpu_ns: seed as u64 + 12,
            visibility_cpu_ns: seed as u64 + 13,
            draw_submit_cpu_ns: seed as u64 + 14,
        }
    }

    fn pass_metadata(
        pass_id: u64,
        kind: RenderPassKind,
        pixels: u64,
        capture: Option<CaptureTimingMetadata>,
    ) -> TimingSpanMetadata {
        TimingSpanMetadata {
            scope_id: 1,
            frame_id: Some(120),
            pass_id: Some(pass_id),
            instance_id: Some(1),
            purpose: TimingSpanPurpose::Pass,
            kind: Some(kind),
            work: PassTimingWork {
                effect_pixels: pixels,
                ..PassTimingWork::default()
            },
            capture,
            replay_execution: None,
            host_timing: None,
            scene_replay: None,
            scene_replay_execution: None,
            checkpoint_command: None,
        }
    }

    fn resolve_test_pass(
        state: &mut TimingState,
        scope: GraphTimingScope,
        metadata: TimingSpanMetadata,
        start_ns: u64,
        end_ns: u64,
    ) {
        let pass = state.begin_pass(scope, metadata).expect("pass slot");
        assert!(state.finish(pass));
        assert!(matches!(
            state.poll_front(true, Some((start_ns, end_ns))),
            PollOutcome::Ready {
                duration_ns: Some(_),
                record: None,
            }
        ));
    }

    fn composite_scene_replay_work(seed: usize) -> CompositeSceneReplayWork {
        let command_start = seed;
        let command_end = seed.saturating_add(3);
        let active_work_rects = seed.saturating_add(2);
        CompositeSceneReplayWork {
            command_start,
            command_end,
            command_count: command_end.saturating_sub(command_start),
            scene_commands_total: seed.saturating_add(10),
            active_work_rects,
            active_work_pixels: seed as u64 + 20,
            command_region_pairs: command_end
                .saturating_sub(command_start)
                .saturating_mul(active_work_rects),
            scene_scan_pairs: seed.saturating_add(10).saturating_mul(active_work_rects),
            pending_checkpoint_requirements: seed.saturating_add(1),
        }
    }

    fn composite_scene_replay_detail(seed: usize) -> CompositeSceneReplayExecutionDetail {
        CompositeSceneReplayExecutionDetail {
            host_cpu_ns: seed as u64 + 11,
            commands_considered: seed.saturating_add(12),
            commands_executed: seed.saturating_add(13),
            draw_calls: seed.saturating_add(14),
            texture_binds: seed.saturating_add(15),
            scene_vbo_uploads: seed.saturating_add(16),
            scene_vbo_upload_bytes: seed.saturating_add(17),
        }
    }

    fn checkpoint_scene_replay_work(seed: usize) -> SceneReplayWork {
        SceneReplayWork {
            command_start: seed,
            command_end: seed.saturating_add(3),
            command_count: 3,
            scene_commands_total: seed.saturating_add(10),
            active_work_rects: seed.saturating_add(2),
            active_work_pixels: seed as u64 + 20,
            command_region_pairs: 3usize.saturating_mul(seed.saturating_add(2)),
            scene_scan_pairs: (seed.saturating_add(10)).saturating_mul(seed.saturating_add(2)),
            pending_checkpoint_requirements: seed.saturating_add(1),
        }
    }

    fn checkpoint_scene_replay_detail(seed: usize) -> SceneReplayExecutionDetail {
        SceneReplayExecutionDetail {
            host_cpu_ns: seed as u64 + 11,
            commands_considered: seed.saturating_add(12),
            commands_executed: seed.saturating_add(13),
            draw_calls: seed.saturating_add(14),
            texture_binds: seed.saturating_add(15),
            scene_vbo_uploads: seed.saturating_add(16),
            scene_vbo_upload_bytes: seed.saturating_add(17),
        }
    }

    fn checkpoint_command_metadata(
        command_index: usize,
        layer: ReplayCommandLayerIdentity,
    ) -> CheckpointReplayCommandTimingMetadata {
        CheckpointReplayCommandTimingMetadata {
            owner_pass_id: 8,
            owner_instance_id: 80,
            owner_kind: RenderPassKind::SceneCapture,
            checkpoint_count: 1,
            command_index,
            layer,
            layer_id: 0,
            sampling: ReplayCommandSampling::ExactNearest,
            planned_clip_count: 1,
            draw_calls: 0,
            vertex_count: 6,
            surface: None,
            resource: None,
            surface_resource_buffer_match: ReplayCommandBufferMatch::NotApplicable,
        }
    }

    fn command_timing_context(
        scope: GraphTimingScope,
        parent: CheckpointSceneReplayTimingSpan,
        reserved_command_count: usize,
    ) -> CheckpointReplayCommandTimingContext {
        CheckpointReplayCommandTimingContext {
            scope,
            parent,
            owner_pass_id: 8,
            owner_instance_id: 80,
            owner_kind: RenderPassKind::SceneCapture,
            checkpoint_count: 1,
            reserved_command_count,
            opened_command_count: 0,
        }
    }

    fn resolve_test_checkpoint_command(
        state: &mut TimingState,
        context: &mut CheckpointReplayCommandTimingContext,
        metadata: CheckpointReplayCommandTimingMetadata,
        timestamps: (u64, u64),
        host: CheckpointReplayCommandHostTiming,
    ) {
        let command = state
            .begin_checkpoint_replay_command(context, metadata)
            .expect("command timing slot");
        assert!(state.finish(command));
        assert!(state.attach_checkpoint_replay_command_execution_detail(
            command,
            metadata.draw_calls,
            host,
        ));
        assert!(matches!(
            state.poll_front(true, Some(timestamps)),
            PollOutcome::Ready {
                duration_ns: Some(_),
                record: None,
            }
        ));
    }

    fn resolve_test_composite_scene_replay(
        state: &mut TimingState,
        scope: GraphTimingScope,
        pass_id: u64,
        instance_id: u64,
        work: CompositeSceneReplayWork,
        detail: Option<CompositeSceneReplayExecutionDetail>,
        start_ns: u64,
        end_ns: u64,
    ) {
        let replay = state
            .begin_composite_scene_replay(scope, pass_id, instance_id, work)
            .expect("composite scene replay slot");
        assert!(state.finish(replay));
        assert_eq!(
            state.attach_composite_scene_replay_execution_detail(replay, detail),
            detail.is_some()
        );
        assert!(matches!(
            state.poll_front(true, Some((start_ns, end_ns))),
            PollOutcome::Ready {
                duration_ns: Some(_),
                record: None,
            }
        ));
    }

    fn resolve_test_checkpoint_scene_replay(
        state: &mut TimingState,
        scope: GraphTimingScope,
        pass_id: u64,
        instance_id: u64,
        owner_kind: RenderPassKind,
        checkpoint_count: usize,
        work: SceneReplayWork,
        detail: Option<SceneReplayExecutionDetail>,
        start_ns: u64,
        end_ns: u64,
    ) {
        let replay = state
            .begin_checkpoint_scene_replay(
                scope,
                pass_id,
                instance_id,
                owner_kind,
                checkpoint_count,
                work,
            )
            .expect("checkpoint scene replay slot");
        assert!(state.finish(replay));
        assert_eq!(
            state.attach_checkpoint_scene_replay_execution_detail(replay, detail),
            detail.is_some()
        );
        assert!(matches!(
            state.poll_front(true, Some((start_ns, end_ns))),
            PollOutcome::Ready {
                duration_ns: Some(_),
                record: None,
            }
        ));
    }

    fn resolve_test_total(
        state: &mut TimingState,
        scope: GraphTimingScope,
        start_ns: u64,
        end_ns: u64,
    ) -> GpuTimingRecord {
        assert!(state.finish(scope.total));
        match state.poll_front(true, Some((start_ns, end_ns))) {
            PollOutcome::Ready {
                record: Some(record),
                ..
            } => record,
            outcome => panic!("unexpected total outcome: {outcome:?}"),
        }
    }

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
            .begin_checkpoint_scene_replay(
                scope,
                8,
                80,
                RenderPassKind::SceneCapture,
                1,
                first_work,
            )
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
            .begin_checkpoint_scene_replay(
                scope,
                8,
                80,
                RenderPassKind::SceneCapture,
                1,
                second_work,
            )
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
                    let pass_id =
                        1 + (instance * CURRENT_PASSES_PER_BLUR_INSTANCE + pass_index) as u64;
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
                    let pass_id =
                        1 + (instance * CURRENT_PASSES_PER_BLUR_INSTANCE + pass_index) as u64;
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
                            state.reserve_checkpoint_replay_command_budget(
                                scope,
                                work.command_count,
                            )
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
        let mut context =
            command_timing_context(scope, SceneReplayTimingSpan { token: checkpoint }, 1);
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

    #[test]
    fn formatting_is_stable_unique_and_distinguishes_checkpoint_passes() {
        let record = GpuTimingRecord {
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
            checkpoint_replay_command_budget_limit:
                MAX_CHECKPOINT_REPLAY_COMMAND_SPANS_PER_GRAPH_SCOPE,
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
}
