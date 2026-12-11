mod format;
use format::*;
mod query;
use query::*;
mod state;
use state::*;
mod aggregate;
use aggregate::*;
mod record;
use record::*;
mod memory;
use memory::*;
mod capture_cost;
pub(crate) use capture_cost::{CaptureCostChoice, CaptureCostKey, geometric_capture_choice};
use capture_cost::{CaptureCostModel, CaptureCostSample};
mod cost;
pub(crate) use cost::CostWork;
use cost::{CostReport, CostSample, GpuCostModel};
mod model;
use model::*;
pub(crate) use model::{
    CaptureExecutionTimingSummary, CaptureTimingMetadata, CaptureTimingMode,
    CheckpointReplayCommandExecutionSpan, CheckpointReplayCommandTimingContext,
    CheckpointReplayCommandTimingMetadata, CheckpointReplayCommandTimingSpan,
    CompositeSceneReplayExecutionDetail, CompositeSceneReplayWork, GraphTimingScope,
    PassTimingWork, ReplayCaptureExecutionDetail, ReplayCommandBufferMatch,
    ReplayCommandLayerIdentity, ReplayCommandSampling, SceneReplayExecutionDetail, SceneReplayWork,
};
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

const GPU_COST_MODEL_ENV: &str = "TYPHON_EFFECT_GPU_COST_MODEL";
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

/// First eight eligible graphs are observed, then one in N. This is
/// opt-in diagnostic sampling, not a scheduling or completion authority.
#[derive(Debug, Default)]
struct GraphScopeSampler {
    attempts: u64,
    interval: u64,
}
impl GraphScopeSampler {
    fn from_interval(interval: u64) -> Self {
        Self {
            attempts: 0,
            interval: if (1..=16).contains(&interval) {
                interval
            } else {
                1
            },
        }
    }
    fn sample(&mut self) -> bool {
        self.attempts = self.attempts.saturating_add(1);
        self.attempts <= 8 || self.interval <= 1 || (self.attempts - 8) % self.interval == 0
    }
}

/// Conditional P34 defaults only affect an explicitly enabled cost model.
fn revised_cost_defaults(
    cost_enabled: bool,
    qualified: bool,
    physical: Option<&std::ffi::OsStr>,
    interval: Option<&str>,
) -> (bool, u64) {
    let preferred = cost_enabled && qualified;
    let physical = cost_enabled && physical.map_or(preferred, |v| v == "1");
    let interval = match interval {
        None if preferred => 4,
        None => 1,
        Some(v) => v
            .parse::<u64>()
            .ok()
            .filter(|n| (1..=16).contains(n))
            .unwrap_or(1),
    };
    (physical, interval)
}

struct ActiveProfiler {
    physical_cost_formats: bool,
    sampler: GraphScopeSampler,
    cost_context_id: Option<u64>,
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
    pub(crate) cost_prediction_ns: Option<u64>,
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

pub(crate) use model::GraphCompletionHistory;

pub(crate) struct EffectGpuProfiler {
    state: ProfilerState,
}

#[allow(clippy::large_enum_variant)]
enum ProfilerState {
    Disabled,
    Unsupported,
    Active(ActiveProfiler),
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
        let cost_enabled = gpu_timing_requested(std::env::var_os(GPU_COST_MODEL_ENV).as_deref());
        let capture_cost_enabled = std::env::var_os("TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST")
            .is_some_and(|v| v == "1")
            || std::env::var_os("TYPHON_EFFECT_REGIONAL_REPLAY_CAPTURE").is_some_and(|v| v == "1")
                && std::env::var_os("TYPHON_EFFECT_ADAPTIVE_CAPTURE_COST")
                    .is_some_and(|v| v == "1");
        static NEXT_COST_CONTEXT: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let cost_context_id = cost_enabled
            .then(|| NEXT_COST_CONTEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let profile = std::env::var_os("TYPHON_EFFECT_PROFILE");
        let qualified = match profile.as_deref() {
            None => !cfg!(test),
            Some(v) => v == "qualified",
        };
        let (physical_cost_formats, sample_interval) = revised_cost_defaults(
            cost_enabled,
            qualified,
            std::env::var_os("TYPHON_EFFECT_COST_PHYSICAL_FORMATS").as_deref(),
            std::env::var("TYPHON_EFFECT_GPU_SAMPLE_INTERVAL")
                .ok()
                .as_deref(),
        );
        Self {
            state: ProfilerState::Active(ActiveProfiler {
                cost_context_id,
                physical_cost_formats,
                sampler: GraphScopeSampler::from_interval(sample_interval),
                path,
                queries,
                timing: TimingState::active(span_capacity)
                    .with_cost_model(cost_enabled)
                    .with_capture_cost_model(capture_cost_enabled),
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

    pub(crate) fn cost_model_enabled(&self) -> bool {
        matches!(&self.state, ProfilerState::Active(active) if active.timing.cost_model.is_some())
    }

    pub(crate) fn physical_cost_formats_enabled(&self) -> bool {
        matches!(&self.state,ProfilerState::Active(active) if active.physical_cost_formats)
    }

    /// Read-only prediction from previously completed scopes. No queries,
    /// training, or speculative draws are issued by admission.
    pub(crate) fn predict_admission_capture(
        &self,
        scope: GraphTimingScope,
        key: CaptureCostKey,
    ) -> Option<u64> {
        let ProfilerState::Active(active) = &self.state else {
            return None;
        };
        active
            .timing
            .capture_cost_model
            .as_ref()?
            .predict_full_target(key, scope.scope_id)
    }

    pub(crate) fn predict_admission_work(
        &self,
        scope: GraphTimingScope,
        work: CostWork,
    ) -> Option<u64> {
        let ProfilerState::Active(active) = &self.state else {
            return None;
        };
        active
            .timing
            .cost_model
            .as_ref()?
            .estimate(work, scope.scope_id)
    }

    pub(crate) fn capture_cost_choice(
        &self,
        key: CaptureCostKey,
        pixels: u64,
        rects: usize,
    ) -> CaptureCostChoice {
        if let ProfilerState::Active(active) = &self.state {
            return active.timing.capture_cost_choice(key, pixels, rects);
        }
        geometric_capture_choice(key, pixels, rects)
    }

    pub(crate) fn capture_cost_history_enabled(&self) -> bool {
        matches!(&self.state, ProfilerState::Active(active) if active.timing.capture_cost_model.is_some())
    }

    pub(crate) fn cost_scope_identity(
        &self,
        scope: Option<GraphTimingScope>,
    ) -> Option<(u64, u64)> {
        let ProfilerState::Active(active) = &self.state else {
            return None;
        };
        Some((active.cost_context_id?, scope?.scope_id))
    }

    pub(crate) fn exclude_target_capture_training(&mut self, scope: Option<GraphTimingScope>) {
        if let (ProfilerState::Active(active), Some(scope)) = (&mut self.state, scope) {
            active
                .timing
                .exclude_target_capture_training(scope.scope_id);
        }
    }

    pub(crate) fn invalidate_cost_scope(&mut self, scope: Option<GraphTimingScope>) {
        if let (ProfilerState::Active(active), Some(scope)) = (&mut self.state, scope) {
            active.timing.invalidate_cost_scope(scope.scope_id);
        }
    }

    pub(crate) fn residency_completion_history(&mut self) -> Option<GraphCompletionHistory> {
        let ProfilerState::Active(active) = &mut self.state else {
            return None;
        };
        Some(
            **active
                .timing
                .residency_completions
                .get_or_insert_with(Default::default),
        )
    }

    pub(crate) fn collect(&mut self, gl: &glow::Context, trace: &EffectExecutionTrace) {
        let ProfilerState::Active(active) = &mut self.state else {
            return;
        };
        let queries = &active.queries;
        let uses_disjoint = active.path.uses_disjoint();
        let cost_enabled = active.timing.cost_model.is_some()
            || active.timing.capture_cost_model.is_some()
            || active.timing.residency_completions.is_some();
        if cost_enabled && uses_disjoint && gpu_disjoint(gl) {
            observe_disjoint(&mut active.timing, true);
            return;
        }
        let mut cost_reports = Vec::new();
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
                if cost_enabled && uses_disjoint && gpu_disjoint(gl) {
                    return QueryResolution::Disjoint;
                }
                QueryResolution::Ready((start_ns, end_ns))
            },
            |record| {
                eprintln!("typhon effect: {}", format_gpu_timing_line(record));
                if let Some(report) = record.cost_report {
                    cost_reports.push((record.frame_id, record.scope_id, report));
                }
            },
        );
        if stopped_for_disjoint || (cost_enabled && uses_disjoint && gpu_disjoint(gl)) {
            observe_disjoint(&mut active.timing, true);
            return;
        }
        for (frame, scope, report) in cost_reports {
            eprintln!(
                "typhon effect: event=effect_gpu_cost context_id={} frame_id={} scope_id={scope} eligible_passes={} invalid_samples={} predicted_passes={} observed_ns={} matched_observed_ns={} predicted_ns={} absolute_error_ns={} physical_pixels={} sample_bytes_proxy={} write_bytes_proxy={} buckets={}",
                active.cost_context_id.unwrap_or(0),
                frame.unwrap_or(0),
                report.eligible_passes,
                report.invalid_samples,
                report.predicted_passes,
                report.observed_ns,
                report.matched_observed_ns,
                report.predicted_ns,
                report.absolute_error_ns,
                report.physical_pixels,
                report.sample_bytes,
                report.write_bytes,
                report.trained_buckets
            );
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

    pub(crate) fn begin_graph_with_sampling(
        &mut self,
        gl: &glow::Context,
        frame_id: Option<u64>,
        allow_sampling: bool,
    ) -> Option<GraphTimingScope> {
        if let ProfilerState::Active(active) = &mut self.state
            && allow_sampling
            && active.timing.cost_model.is_some()
            && active.timing.capture_cost_model.is_none()
            && active.timing.residency_completions.is_none()
            && !active.stall_diagnostics_enabled
            && !active.sampler.sample()
        {
            // Advance the age clock even when no query is issued.
            active.timing.skip_scope();
            return None;
        }
        self.begin_graph(gl, frame_id)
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
            cost_prediction_ns: active.timing.pass_cost_prediction(token),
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
                cost_context_id: None,
                physical_cost_formats: false,
                sampler: GraphScopeSampler::from_interval(1),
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
mod tests;
