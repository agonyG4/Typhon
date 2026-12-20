mod sampling;
#[cfg(test)]
use sampling::physical_coverage_to_logical_rect;
pub use sampling::required_input_region;
mod builder;
use builder::GraphBuilder;
mod diagnostics;
#[cfg(test)]
use diagnostics::region_pixels;
mod instance;
use instance::{InstanceCompilePlan, ceil_div, compile_instance, scaled_dimension};
mod optimizer;
#[cfg(test)]
use optimizer::{
    build_pass_position_map, terminal_kawase_tail_rewrite, valid_terminal_local_stage_chain,
};
use optimizer::{
    fuse_compatible_local_stages, fuse_terminal_kawase_composites, peak_live_intermediates,
    rebuild_texture_lifetimes,
};
mod demand;
pub use demand::*;
mod incremental;
mod topology;
#[cfg(test)]
use demand::{debug_effect_dependency_coverage, graph_execution_metadata_is_complete};
pub(crate) use topology::PreparedGraphTopology;
use topology::cached_graph_topology;
mod builtin;
pub use builtin::*;
use std::{num::NonZeroU16, sync::Arc};

use crate::compositor::{
    EffectAnchor, EffectAnchorScope, ResolvedEffectInstance, ResolvedEffectScene, VisualGroupId,
};

use super::checkpoint_pruning::{
    EffectCheckpointDependencyPruningPlan, apply_checkpoint_dependency_pruning_plan,
    disabled_pruning_plan, plan_effect_checkpoint_dependency_pruning,
};
use super::registry::EffectRegistry;
use super::render_graph_demand::{
    EffectDemandPlannerPolicy, EffectDemandRegionalFallbackReason,
    configured_effect_demand_planner_policy, plan_regional_effect_demand,
};
use super::{
    BUILTIN_EFFECT_PROGRAM_ID, ColorMatrixSpec, DualKawaseBlurSpec, EffectAlphaMode,
    EffectCoverage, EffectFailurePolicy, EffectFrameDemand, EffectInstanceId, EffectNode,
    EffectNodeId, EffectNodeKind, EffectOutsets, EffectProgram, EffectProgramId, EffectRect,
    EffectRegion, EffectRegionClipFallback, EffectSource, EffectValidationError,
    EffectWorkingSpace, MAX_EFFECT_PROGRAM_NODES, NoiseKind, NoiseSpec, ValidatedEffectProgram,
    plan_cached_effect_damage, validate_effect_program,
};

pub const MAX_GRAPH_TEXTURES: usize = 4096;
pub const MAX_GRAPH_PASSES: usize = 4096;
pub const BUILTIN_BACKGROUND_BLUR_NAME: &str = "system.background_blur";

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PeakLiveWorkCounters {
    pass_position_map_entries: usize,
    interval_insertions: usize,
    sweep_steps: usize,
    graph_compiles: usize,
    instance_compiles: usize,
    node_visits: usize,
    program_lookup_map_builds: usize,
    output_map_builds: usize,
}

#[cfg(test)]
thread_local! {
    static PEAK_LIVE_WORK_COUNTERS: std::cell::Cell<PeakLiveWorkCounters> =
        const {
            std::cell::Cell::new(PeakLiveWorkCounters {
                pass_position_map_entries: 0,
                interval_insertions: 0,
                sweep_steps: 0,
                graph_compiles: 0,
                instance_compiles: 0,
                node_visits: 0,
                program_lookup_map_builds: 0,
                output_map_builds: 0,
            })
        };
}

#[cfg(test)]
thread_local! {
    static CHECKPOINT_INTERSECTION_CHECKS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_peak_live_work_counters() {
    PEAK_LIVE_WORK_COUNTERS.with(|counters| counters.set(PeakLiveWorkCounters::default()));
    CHECKPOINT_INTERSECTION_CHECKS.with(|checks| checks.set(0));
}

#[cfg(test)]
fn peak_live_work_counters() -> PeakLiveWorkCounters {
    PEAK_LIVE_WORK_COUNTERS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn note_peak_live_interval_insertion() {
    PEAK_LIVE_WORK_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.interval_insertions += 1;
        counters.set(value);
    });
}

#[cfg(test)]
fn note_peak_live_pass_position_map_entry() {
    PEAK_LIVE_WORK_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.pass_position_map_entries += 1;
        counters.set(value);
    });
}

#[cfg(test)]
fn note_peak_live_sweep_step() {
    PEAK_LIVE_WORK_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.sweep_steps += 1;
        counters.set(value);
    });
}

#[cfg(test)]
fn note_graph_compile() {
    PEAK_LIVE_WORK_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.graph_compiles += 1;
        counters.set(value);
    });
}

#[cfg(test)]
fn note_instance_compile() {
    PEAK_LIVE_WORK_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.instance_compiles += 1;
        counters.set(value);
    });
}

#[cfg(test)]
fn note_node_visit() {
    PEAK_LIVE_WORK_COUNTERS.with(|counters| {
        let mut value = counters.get();
        value.node_visits += 1;
        counters.set(value);
    });
}

#[cfg(test)]
fn note_checkpoint_intersection_check() {
    CHECKPOINT_INTERSECTION_CHECKS.with(|checks| checks.set(checks.get() + 1));
}

#[cfg(test)]
fn checkpoint_intersection_checks() -> usize {
    CHECKPOINT_INTERSECTION_CHECKS.with(std::cell::Cell::get)
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GraphTextureId(NonZeroU16);

impl GraphTextureId {
    pub fn new(value: u16) -> Option<Self> {
        NonZeroU16::new(value).map(Self)
    }

    pub const fn get(self) -> u16 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GraphPassId(NonZeroU16);

impl GraphPassId {
    pub fn new(value: u16) -> Option<Self> {
        NonZeroU16::new(value).map(Self)
    }

    pub const fn get(self) -> u16 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphTextureSource {
    Output,
    CapturedScene,
    CapturedTarget,
    Intermediate,
    /// A frame-owned shared backdrop texture materialized outside ordinary
    /// per-instance graph ownership.
    PrecomputedBackdrop,
    Static(super::StaticTextureId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphTextureOrigin {
    BottomLeft,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphTexturePlan {
    pub id: GraphTextureId,
    pub source: GraphTextureSource,
    pub width: u32,
    pub height: u32,
    pub domain: EffectRect,
    pub working_space: EffectWorkingSpace,
    pub origin: GraphTextureOrigin,
    pub first_use: Option<GraphPassId>,
    pub last_use: Option<GraphPassId>,
}

/// Physical texel coverage in logical-top texture coordinates.
///
/// The rectangle is half-open: `[left, right) x [top, bottom)`. It deliberately
/// does not encode framebuffer origin or OpenGL's Y direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphTexturePhysicalRect {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl GraphTexturePhysicalRect {
    pub const fn width(self) -> u32 {
        self.right.saturating_sub(self.left)
    }

    pub const fn height(self) -> u32 {
        self.bottom.saturating_sub(self.top)
    }

    pub const fn contains(self, x: u32, y: u32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

// Callers clip edges to the source dimension before scaling. The product
// of two u32 values fits u64, and the quotient cannot exceed the target.
fn scale_texture_edge(local: u32, target: u32, source: u32, round_up: bool) -> u32 {
    debug_assert!(source != 0 && local <= source);
    if source == target || local == 0 {
        return local;
    }
    if local == source {
        return target;
    }
    let numerator = u64::from(local) * u64::from(target);
    let denominator = u64::from(source);
    let value = if round_up {
        numerator.div_ceil(denominator)
    } else {
        numerator / denominator
    };
    value as u32
}

/// Converts a logical damage rectangle to the physical texels the fullscreen
/// executor rasterizes before any framebuffer-origin Y conversion.
pub fn logical_rect_to_physical_coverage(
    rect: EffectRect,
    texture: &GraphTexturePlan,
) -> Option<GraphTexturePhysicalRect> {
    if texture.width == 0
        || texture.height == 0
        || texture.domain.width == 0
        || texture.domain.height == 0
    {
        return None;
    }
    let clipped = rect.intersect(texture.domain)?;
    let local_left = u32::try_from(i64::from(clipped.x) - i64::from(texture.domain.x)).ok()?;
    let local_top = u32::try_from(i64::from(clipped.y) - i64::from(texture.domain.y)).ok()?;
    let local_right =
        u32::try_from(i64::from(clipped.right()) - i64::from(texture.domain.x)).ok()?;
    let local_bottom =
        u32::try_from(i64::from(clipped.bottom()) - i64::from(texture.domain.y)).ok()?;
    let coverage = GraphTexturePhysicalRect {
        left: scale_texture_edge(local_left, texture.width, texture.domain.width, false),
        top: scale_texture_edge(local_top, texture.height, texture.domain.height, false),
        right: scale_texture_edge(local_right, texture.width, texture.domain.width, true),
        bottom: scale_texture_edge(local_bottom, texture.height, texture.domain.height, true),
    };
    (coverage.width() > 0 && coverage.height() > 0).then_some(coverage)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderPassKind {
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EffectColorConversion {
    #[default]
    None,
    DecodeSrgbToLinear,
    EncodeLinearToSrgb,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledRenderPass {
    pub id: GraphPassId,
    pub kind: RenderPassKind,
    /// This is the level-zero full-resolution Up2 in a Dual Kawase node.
    pub final_kawase_upsample: bool,
    pub inputs: Vec<GraphTextureId>,
    pub output: Option<GraphTextureId>,
    pub damage: EffectRegion,
    pub instance: EffectInstanceId,
    pub anchor: EffectAnchor,
    pub blur_radius: Option<f32>,
    pub stage: Option<EffectNodeKind>,
    pub fused_stages: Vec<EffectNodeKind>,
    pub parameter_block: super::EffectParameterBlock,
    /// Present only on the final composite pass; intermediate processing stays opaque.
    pub coverage: Option<EffectCoverage>,
    pub alpha_mode: EffectAlphaMode,
    pub encode_output: bool,
    pub color_conversion: EffectColorConversion,
    pub checkpoint_dependencies: Vec<GraphPassId>,
    pub visual_group: Option<VisualGroupId>,
    /// Final composite opacity supplied by the instance; `None` uses the
    /// visual group's presentation opacity.
    pub composite_opacity: Option<f32>,
    pub anchor_scope: EffectAnchorScope,
    pub visible_clip_fallback: Option<(usize, usize)>,
    /// Physical terminal Kawase/material work carried by the final Composite.
    pub terminal_kawase: Option<CompiledTerminalKawaseComposite>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledTerminalKawaseComposite {
    pub blur_radius: f32,
    pub local_stage: EffectNodeKind,
    pub fused_local_stages: Vec<EffectNodeKind>,
    pub virtual_full_resolution: CompiledTerminalTextureLayout,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompiledTerminalTextureLayout {
    pub width: u32,
    pub height: u32,
    pub domain: EffectRect,
    pub working_space: EffectWorkingSpace,
    pub origin: GraphTextureOrigin,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RenderGraphCompileStats {
    pub effect_instances: usize,
    pub passes: usize,
    pub textures: usize,
    pub intermediate_textures: usize,
    pub peak_live_intermediates: usize,
    pub region_representation_overflows: usize,
    pub visible_clip_fallbacks: usize,
    pub work_region_bbox_coalesces: usize,
    pub terminal_blur_fusion_candidates: usize,
    pub terminal_blur_fusions: usize,
    pub terminal_blur_passes_elided: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledFrameGraph {
    pub passes: Vec<CompiledRenderPass>,
    pub textures: Vec<GraphTexturePlan>,
    pub instances: Vec<CompiledEffectInstance>,
    pub final_damage: EffectRegion,
    pub stats: RenderGraphCompileStats,
}

/// Immutable frame-level description of the shared synthesized-window
/// backdrop experiment. The consumer graph treats its materialized result as
/// an external source; the frame executor owns the separate capture/blur
/// lifecycle.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledPrecomputedBackdropPlan {
    pub baseline_instance: EffectInstanceId,
    pub baseline_anchor: EffectAnchor,
    pub baseline_scene_order: crate::compositor::EffectSceneOrder,
    pub baseline_anchor_scope: EffectAnchorScope,
    pub baseline_visual_group: Option<VisualGroupId>,
    pub consumers: Vec<CompiledPrecomputedBackdropConsumer>,
    pub capture_domain: EffectRect,
    pub blur: DualKawaseBlurSpec,
    pub working_space: EffectWorkingSpace,
    /// One full-output capture plus a down/up level for every Kawase pass.
    pub build_passes: usize,
}

/// Frame-shared work that materializes one synthesized-window backdrop.
/// Stages intentionally carry no ordinary effect-instance identity.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledPrecomputedBackdropBuild {
    pub capture: PrecomputedBackdropCapturePlan,
    pub blur: DualKawaseBlurSpec,
    pub output_bounds: EffectRect,
    pub working_space: EffectWorkingSpace,
    pub stages: Vec<PrecomputedBackdropBuildStage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrecomputedBackdropCapturePlan {
    pub domain: EffectRect,
    pub width: u32,
    pub height: u32,
    pub working_space: EffectWorkingSpace,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrecomputedBackdropBuildStage {
    SceneCaptureReplay,
    KawaseDownsample { level: u8, width: u32, height: u32 },
    KawaseUpsample { level: u8, width: u32, height: u32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompiledPrecomputedBackdropConsumer {
    pub instance: EffectInstanceId,
    pub texture: GraphTextureId,
}

/// Exact execution remains available for same-frame fallback. The optional
/// optimized graph only replaces eligible synthesized backdrop legs.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledFrameExecutionVariants {
    pub exact: FrameExecutionPlan,
    pub precomputed_graph: Option<CompiledFrameGraph>,
    pub precomputed_backdrop: Option<CompiledPrecomputedBackdropPlan>,
    pub eligible_instances: usize,
    pub checkpoint_dependency_pruning: EffectCheckpointDependencyPruningPlan,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameExecutionCompileOptions {
    pub precomputed_window_blur: bool,
    pub terminal_kawase_fusion: bool,
    /// Apply exact-graph dependency pruning only after precomputed eligibility
    /// and graph construction have completed on the conservative graph.
    pub checkpoint_dependency_pruning: bool,
    /// The renderer holds a cached shared backdrop whose replayed prefix
    /// matches this frame, so shell consumers sample a texture that cannot
    /// change: only damage inside their own influence needs a repaint, not
    /// damage within the blur's sample reach.
    pub shell_backdrop_static: bool,
}

pub fn compile_precomputed_backdrop_build(
    plan: &CompiledPrecomputedBackdropPlan,
    output_bounds: EffectRect,
) -> CompiledPrecomputedBackdropBuild {
    let processing_width = scaled_dimension(output_bounds.width, plan.blur.scale);
    let processing_height = scaled_dimension(output_bounds.height, plan.blur.scale);
    let passes = plan.blur.passes;
    let mut stages = Vec::with_capacity(1 + 2 * usize::from(passes));
    stages.push(PrecomputedBackdropBuildStage::SceneCaptureReplay);
    for level in 1..=passes {
        let divisor = 1_u32 << level.min(31);
        stages.push(PrecomputedBackdropBuildStage::KawaseDownsample {
            level,
            width: ceil_div(processing_width, divisor),
            height: ceil_div(processing_height, divisor),
        });
    }
    for level in 1..=passes {
        let divisor = 1_u32 << (passes - level).min(31);
        stages.push(PrecomputedBackdropBuildStage::KawaseUpsample {
            level,
            width: ceil_div(processing_width, divisor),
            height: ceil_div(processing_height, divisor),
        });
    }
    CompiledPrecomputedBackdropBuild {
        capture: PrecomputedBackdropCapturePlan {
            domain: output_bounds,
            width: output_bounds.width,
            height: output_bounds.height,
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
        },
        blur: plan.blur,
        output_bounds,
        working_space: plan.working_space,
        stages,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledEffectInstance {
    pub id: EffectInstanceId,
    pub semantic_signature: u64,
    pub frame_demand: EffectFrameDemand,
    pub output_influence_region: EffectRegion,
    pub capture_region: EffectRegion,
    pub dependencies: Vec<EffectInstanceId>,
    /// How far, in output pixels, a backdrop change spreads into this
    /// instance's processed texture.
    pub sample_radius: (u32, u32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FrameExecutionPlan {
    LegacyScene,
    EffectGraph(CompiledFrameGraph),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderGraphCompileError {
    MissingProgram(EffectProgramId),
    InvalidGraph(EffectValidationError),
    TooManyTextures,
    TooManyPasses,
    TextureIdOverflow,
    UnsupportedNode(EffectNodeId),
    UnsupportedStaticTexture(super::StaticTextureId),
}

impl std::fmt::Display for RenderGraphCompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for RenderGraphCompileError {}

pub fn compile_frame_execution_plan(
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
) -> Result<FrameExecutionPlan, RenderGraphCompileError> {
    compile_frame_execution_graph(
        scene,
        source_damage,
        output_bounds,
        registry,
        &[],
        None,
        ShellConsumerDamage::NONE,
        false,
    )
}

/// Compile the exact graph and, when explicitly requested and eligible, a
/// separate optimized graph plus its immutable frame-level preblur plan.
/// Callers retain `exact` for same-frame fallback until shared preparation has
/// completed successfully.
pub fn compile_frame_execution_variants(
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
    precomputed_window_blur_enabled: bool,
) -> Result<CompiledFrameExecutionVariants, RenderGraphCompileError> {
    compile_frame_execution_variants_with_options(
        scene,
        source_damage,
        output_bounds,
        registry,
        FrameExecutionCompileOptions {
            precomputed_window_blur: precomputed_window_blur_enabled,
            terminal_kawase_fusion: false,
            checkpoint_dependency_pruning: false,
            shell_backdrop_static: false,
        },
    )
}

/// Immutable compiled plans for the renderer. The owned API remains
/// available for callers that intentionally mutate a graph.
#[derive(Clone, Debug)]
pub struct SharedFrameExecutionVariants {
    pub exact: Arc<FrameExecutionPlan>,
    pub precomputed: Option<Arc<FrameExecutionPlan>>,
    pub precomputed_backdrop: Option<Arc<CompiledPrecomputedBackdropPlan>>,
    pub eligible_instances: usize,
    pub checkpoint_dependency_pruning: Arc<EffectCheckpointDependencyPruningPlan>,
}

impl From<CompiledFrameExecutionVariants> for SharedFrameExecutionVariants {
    fn from(owned: CompiledFrameExecutionVariants) -> Self {
        Self {
            exact: Arc::new(owned.exact),
            precomputed: owned
                .precomputed_graph
                .map(|graph| Arc::new(FrameExecutionPlan::EffectGraph(graph))),
            precomputed_backdrop: owned.precomputed_backdrop.map(Arc::new),
            eligible_instances: owned.eligible_instances,
            checkpoint_dependency_pruning: Arc::new(owned.checkpoint_dependency_pruning),
        }
    }
}

impl SharedFrameExecutionVariants {
    fn to_owned_variants(&self) -> CompiledFrameExecutionVariants {
        CompiledFrameExecutionVariants {
            exact: self.exact.as_ref().clone(),
            precomputed_graph: self.precomputed.as_deref().and_then(|plan| match plan {
                FrameExecutionPlan::EffectGraph(graph) => Some(graph.clone()),
                FrameExecutionPlan::LegacyScene => None,
            }),
            precomputed_backdrop: self.precomputed_backdrop.as_deref().cloned(),
            eligible_instances: self.eligible_instances,
            checkpoint_dependency_pruning: self.checkpoint_dependency_pruning.as_ref().clone(),
        }
    }
}

/// Compile exact causal execution with explicitly selected physical graph
/// optimizations. Terminal Kawase fusion remains exact; precomputed backdrop
/// construction remains a separate, non-causal execution variant.
pub fn compile_frame_execution_variants_with_options(
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
    options: FrameExecutionCompileOptions,
) -> Result<CompiledFrameExecutionVariants, RenderGraphCompileError> {
    compile_shared_frame_execution_variants_with_options(
        scene,
        source_damage,
        output_bounds,
        registry,
        options,
    )
    .map(|variants| variants.to_owned_variants())
}

/// Reuse immutable execution graphs without cloning their textures, passes,
/// or dependency lists on cache hits. Keys retain exact input comparison.
pub fn compile_shared_frame_execution_variants_with_options(
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
    options: FrameExecutionCompileOptions,
) -> Result<SharedFrameExecutionVariants, RenderGraphCompileError> {
    if let Some(variants) = FRAME_COMPILE_MEMO.with(|memo| {
        memo.borrow_mut()
            .lookup(scene, source_damage, output_bounds, registry, options)
    }) {
        compile_memo_trace::note_hit();
        return Ok(variants);
    }
    let incremental = if incremental::enabled() {
        FRAME_COMPILE_MEMO.with(|memo| {
            memo.borrow()
                .refresh(scene, source_damage, output_bounds, registry, options)
        })
    } else {
        None
    };
    if incremental.is_some() {
        compile_memo_trace::note_incremental_hit();
    }
    if compile_memo_trace::enabled() {
        FRAME_COMPILE_MEMO.with(|memo| {
            compile_memo_trace::note_miss(
                memo.borrow().entries.front(),
                scene,
                source_damage,
                output_bounds,
                registry,
                options,
            )
        });
    }
    let variants = match incremental {
        Some(variants) => variants,
        None => SharedFrameExecutionVariants::from(
            compile_frame_execution_variants_with_options_uncached(
                scene,
                source_damage,
                output_bounds,
                registry,
                options,
            )?,
        ),
    };
    FRAME_COMPILE_MEMO.with(|memo| {
        memo.borrow_mut().store(
            scene,
            source_damage,
            output_bounds,
            registry,
            options,
            variants.clone(),
        )
    });
    Ok(variants)
}

/// Graph compilation is a pure function of its inputs; frames whose effect
/// scene, source damage and options repeat (a client redrawing the same
/// rect, an animation-free desktop) reuse the previous compilation. Inputs
/// are compared exactly. Three bounded entries cover the shell-static retry
/// and the intervening-draw demotion without evicting the initial plan.
#[derive(Default)]
struct FrameCompileMemo {
    entries: std::collections::VecDeque<FrameCompileMemoEntry>,
}

struct FrameCompileMemoEntry {
    scene: ResolvedEffectScene,
    source_damage: EffectRegion,
    output_bounds: EffectRect,
    registry: EffectRegistry,
    options: FrameExecutionCompileOptions,
    variants: SharedFrameExecutionVariants,
}

const FRAME_COMPILE_MEMO_ENTRIES: usize = 3;

/// `TYPHON_COMPILE_MEMO_TRACE=1` logs, every 600 lookups, how many hit the
/// memo and which input first differed from the newest entry on each miss.
mod compile_memo_trace {
    use super::*;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    const REASONS: [&str; 18] = [
        "empty",
        "options",
        "output_bounds",
        "source_damage",
        "summary",
        "shared_backdrop_point",
        "instance_count",
        "registry",
        "inst.id",
        "inst.program",
        "inst.anchor",
        "inst.region",
        "inst.target_bounds",
        "inst.parameter_block",
        "inst.coverage",
        "inst.signature",
        "inst.frame_demand",
        "inst.other",
    ];
    static HITS: AtomicU64 = AtomicU64::new(0);
    static INCREMENTAL_HITS: AtomicU64 = AtomicU64::new(0);
    static MISSES: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

    pub(super) fn enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| {
            std::env::var_os("TYPHON_COMPILE_MEMO_TRACE").is_some_and(|value| value == "1")
        })
    }

    pub(super) fn note_hit() {
        if enabled() {
            HITS.fetch_add(1, Ordering::Relaxed);
            maybe_report();
        }
    }

    pub(super) fn note_incremental_hit() {
        if enabled() {
            INCREMENTAL_HITS.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn note_miss(
        newest: Option<&FrameCompileMemoEntry>,
        scene: &ResolvedEffectScene,
        source_damage: &EffectRegion,
        output_bounds: EffectRect,
        registry: &EffectRegistry,
        options: FrameExecutionCompileOptions,
    ) {
        let reason = match newest {
            None => 0,
            Some(entry) if entry.options != options => 1,
            Some(entry) if entry.output_bounds != output_bounds => 2,
            Some(entry) if entry.source_damage != *source_damage => 3,
            Some(entry) if entry.scene.summary != scene.summary => 4,
            Some(entry) if entry.scene.shared_backdrop_point != scene.shared_backdrop_point => 5,
            Some(entry) if entry.scene.instances.len() != scene.instances.len() => 6,
            Some(entry) if entry.registry != *registry => 7,
            Some(entry) => entry
                .scene
                .instances
                .iter()
                .zip(&scene.instances)
                .find_map(|(old, new)| {
                    Some(if old.id != new.id {
                        8
                    } else if old.program != new.program {
                        9
                    } else if old.anchor != new.anchor {
                        10
                    } else if old.region != new.region {
                        11
                    } else if old.target_bounds != new.target_bounds {
                        12
                    } else if old.parameter_block != new.parameter_block {
                        13
                    } else if old.coverage != new.coverage {
                        14
                    } else if old.signature != new.signature {
                        15
                    } else if old.frame_demand != new.frame_demand {
                        16
                    } else if old != new {
                        17
                    } else {
                        return None;
                    })
                })
                .unwrap_or(17),
        };
        MISSES[reason].fetch_add(1, Ordering::Relaxed);
        maybe_report();
    }

    fn maybe_report() {
        let hits = HITS.load(Ordering::Relaxed);
        let misses: u64 = MISSES
            .iter()
            .map(|value| value.load(Ordering::Relaxed))
            .sum();
        if (hits + misses) % 600 != 0 {
            return;
        }
        let reasons = REASONS
            .iter()
            .zip(&MISSES)
            .filter_map(|(name, count)| {
                let count = count.load(Ordering::Relaxed);
                (count > 0).then(|| format!("{name}={count}"))
            })
            .collect::<Vec<_>>()
            .join(" ");
        let incremental_hits = INCREMENTAL_HITS.load(Ordering::Relaxed);
        eprintln!(
            "typhon.compile_memo hits={hits} misses={misses} incremental_hits={incremental_hits} {reasons}"
        );
    }
}

/// The compiler never reads the scene's generation or its generation-salted
/// signature, which change every frame; compare only what it consumes.
fn same_compile_scene(left: &ResolvedEffectScene, right: &ResolvedEffectScene) -> bool {
    left.summary == right.summary
        && left.shared_backdrop_point == right.shared_backdrop_point
        && left.instances == right.instances
}

thread_local! {
    static FRAME_COMPILE_MEMO: std::cell::RefCell<FrameCompileMemo> =
        std::cell::RefCell::new(FrameCompileMemo::default());
}

impl FrameCompileMemo {
    fn lookup(
        &mut self,
        scene: &ResolvedEffectScene,
        source_damage: &EffectRegion,
        output_bounds: EffectRect,
        registry: &EffectRegistry,
        options: FrameExecutionCompileOptions,
    ) -> Option<SharedFrameExecutionVariants> {
        let index = self.entries.iter().position(|entry| {
            entry.options == options
                && entry.output_bounds == output_bounds
                && entry.source_damage == *source_damage
                && same_compile_scene(&entry.scene, scene)
                && entry.registry.same_compile_registry(registry)
        })?;
        // Exact-key LRU: a hit protects a frequently reused graph from the
        // occasional compilation caused by resize or changing damage.
        if index != 0 {
            let entry = self.entries.remove(index).expect("matched memo entry");
            self.entries.push_front(entry);
        }
        self.entries.front().map(|entry| entry.variants.clone())
    }

    fn refresh(
        &self,
        scene: &ResolvedEffectScene,
        source_damage: &EffectRegion,
        output_bounds: EffectRect,
        registry: &EffectRegistry,
        options: FrameExecutionCompileOptions,
    ) -> Option<SharedFrameExecutionVariants> {
        let entry = self.entries.iter().find(|entry| {
            entry.options == options
                && entry.output_bounds == output_bounds
                && same_compile_scene(&entry.scene, scene)
                && entry.registry.same_compile_registry(registry)
        })?;
        incremental::refresh_variants(
            &entry.variants,
            scene,
            source_damage,
            output_bounds,
            registry,
            options,
        )
    }

    fn store(
        &mut self,
        scene: &ResolvedEffectScene,
        source_damage: &EffectRegion,
        output_bounds: EffectRect,
        registry: &EffectRegistry,
        options: FrameExecutionCompileOptions,
        variants: SharedFrameExecutionVariants,
    ) {
        if self.entries.len() == FRAME_COMPILE_MEMO_ENTRIES {
            self.entries.pop_back();
        }
        self.entries.push_front(FrameCompileMemoEntry {
            scene: scene.clone(),
            source_damage: source_damage.clone(),
            output_bounds,
            registry: registry.clone(),
            options,
            variants,
        });
    }
}

/// Experimental resolution cap for shared background blur. The exact graph
/// remains unchanged, including its terminal fusion and fallback.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SharedBlurResolution {
    #[default]
    Full,
    Half,
    Quarter,
    Adaptive,
}

impl SharedBlurResolution {
    fn from_environment() -> Self {
        static POLICY: std::sync::OnceLock<SharedBlurResolution> = std::sync::OnceLock::new();
        *POLICY.get_or_init(
            || match std::env::var("TYPHON_SHARED_BLUR_SCALE").as_deref() {
                Ok("half" | "0.5") => Self::Half,
                Ok("quarter" | "0.25") => Self::Quarter,
                Ok("auto") => Self::Adaptive,
                _ => Self::Full,
            },
        )
    }

    /// Keep the approximate sigma and coarsest sampling lattice by replacing
    /// a level with a factor-two reduction in the working resolution.
    /// This is not pixel equivalent; it remains opt-in.
    pub fn resolve(self, blur: DualKawaseBlurSpec) -> DualKawaseBlurSpec {
        if blur.scale != 1.0 {
            return blur;
        }
        let skip = match self {
            Self::Full => 0,
            Self::Half if blur.passes >= 3 => 1,
            Self::Quarter | Self::Adaptive if blur.passes >= 5 => 2,
            Self::Quarter | Self::Adaptive if blur.passes >= 3 => 1,
            _ => 0,
        };
        DualKawaseBlurSpec {
            passes: blur.passes - skip,
            scale: 1.0 / f32::from(1u8 << skip),
            ..blur
        }
    }
}

fn compile_frame_execution_variants_with_options_uncached(
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
    options: FrameExecutionCompileOptions,
) -> Result<CompiledFrameExecutionVariants, RenderGraphCompileError> {
    compile_frame_execution_variants_with_shared_resolution(
        scene,
        source_damage,
        output_bounds,
        registry,
        options,
        SharedBlurResolution::from_environment(),
    )
}

/// Explicit, uncached entry point for visual qualification of experimental
/// shared blur resolutions without changing the process-wide policy.
pub fn compile_frame_execution_variants_with_shared_resolution(
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
    options: FrameExecutionCompileOptions,
    shared_resolution: SharedBlurResolution,
) -> Result<CompiledFrameExecutionVariants, RenderGraphCompileError> {
    let mut variants = compile_frame_execution_variants_unpruned(
        scene,
        source_damage,
        output_bounds,
        registry,
        options,
        shared_resolution,
    )?;
    match &mut variants.exact {
        FrameExecutionPlan::LegacyScene => {
            variants.checkpoint_dependency_pruning = disabled_pruning_plan(None);
        }
        FrameExecutionPlan::EffectGraph(graph) if options.checkpoint_dependency_pruning => {
            let plan = plan_effect_checkpoint_dependency_pruning(graph);
            variants.checkpoint_dependency_pruning =
                apply_checkpoint_dependency_pruning_plan(graph, plan);
        }
        FrameExecutionPlan::EffectGraph(graph) => {
            variants.checkpoint_dependency_pruning = disabled_pruning_plan(Some(graph));
        }
    }
    Ok(variants)
}

fn compile_frame_execution_variants_unpruned(
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
    options: FrameExecutionCompileOptions,
    shared_resolution: SharedBlurResolution,
) -> Result<CompiledFrameExecutionVariants, RenderGraphCompileError> {
    let exact = compile_frame_execution_graph(
        scene,
        source_damage,
        output_bounds,
        registry,
        &[],
        None,
        ShellConsumerDamage::NONE,
        options.terminal_kawase_fusion,
    )?;
    // Shell layer blurs sample the backdrop below every window. That is only
    // a faithful backdrop when no other effect composites below the point:
    // the shared capture replays scene commands, not effect outputs.
    let shell_point = scene.shared_backdrop_point.filter(|point| {
        scene
            .instances
            .iter()
            .all(|instance| instance.scene_order >= point.scene_order)
    });
    let mut eligible = scene
        .instances
        .iter()
        .filter_map(|instance| {
            if instance.region.is_empty() {
                return None;
            }
            let shell = shell_point.is_some() && precomputed_shell_blur_instance(instance);
            let window =
                options.precomputed_window_blur && precomputed_window_blur_instance(instance);
            if !shell && !window {
                return None;
            }
            let program = registry.get(instance.program)?;
            canonical_builtin_blur_spec(program).map(|blur| (instance, blur))
        })
        .collect::<Vec<_>>();
    eligible.sort_by_key(|(instance, _)| (instance.scene_order, instance.id));
    // All consumers share one backdrop, so they must agree on its blur.
    if let Some((_, first_blur)) = eligible.first().copied() {
        eligible.retain(|(_, blur)| *blur == first_blur);
    }
    let eligible_instances = eligible.len();
    let uses_shell_point = shell_point.is_some()
        && eligible
            .iter()
            .any(|(instance, _)| precomputed_shell_blur_instance(instance));
    // One consumer is enough: the shared backdrop is cached across frames, so
    // a window moving over an unchanged wallpaper reuses it, while a
    // window-local capture changes domain and refreshes on every move.
    if eligible_instances == 0 {
        return Ok(CompiledFrameExecutionVariants {
            exact,
            precomputed_graph: None,
            precomputed_backdrop: None,
            eligible_instances,
            checkpoint_dependency_pruning: EffectCheckpointDependencyPruningPlan::default(),
        });
    }

    let has_independent_capture = |instance| match &exact {
        FrameExecutionPlan::EffectGraph(graph) => graph
            .passes
            .iter()
            .find(|pass| pass.instance == instance && pass.kind == RenderPassKind::SceneCapture)
            .is_some_and(|pass| pass.checkpoint_dependencies.is_empty()),
        FrameExecutionPlan::LegacyScene => false,
    };
    if !uses_shell_point && !has_independent_capture(eligible[0].0.id) {
        return Ok(CompiledFrameExecutionVariants {
            exact,
            precomputed_graph: None,
            precomputed_backdrop: None,
            eligible_instances,
            checkpoint_dependency_pruning: EffectCheckpointDependencyPruningPlan::default(),
        });
    }
    // The shared capture replays scene commands only. A window whose exact
    // capture samples an earlier effect must keep its own checkpoint capture.
    eligible.retain(|(instance, _)| {
        (uses_shell_point && precomputed_shell_blur_instance(instance))
            || has_independent_capture(instance.id)
    });
    let (baseline, blur) = eligible[0];
    let blur = shared_resolution.resolve(blur);
    let eligible_instances = eligible.len();
    let candidates = eligible
        .iter()
        .map(|(instance, _)| instance.id)
        .collect::<Vec<_>>();
    let shell_consumers = if uses_shell_point {
        eligible
            .iter()
            .filter(|(instance, _)| precomputed_shell_blur_instance(instance))
            .map(|(instance, _)| instance.id)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let precomputed_graph = match compile_frame_execution_graph(
        scene,
        source_damage,
        output_bounds,
        registry,
        &candidates,
        Some(blur),
        ShellConsumerDamage {
            consumers: &shell_consumers,
            backdrop_static: options.shell_backdrop_static,
        },
        options.terminal_kawase_fusion,
    )? {
        FrameExecutionPlan::LegacyScene => None,
        FrameExecutionPlan::EffectGraph(graph) => Some(graph),
    };
    let Some(graph) = precomputed_graph.as_ref() else {
        return Ok(CompiledFrameExecutionVariants {
            exact,
            precomputed_graph: None,
            precomputed_backdrop: None,
            eligible_instances,
            checkpoint_dependency_pruning: EffectCheckpointDependencyPruningPlan::default(),
        });
    };
    let consumers = candidates
        .iter()
        .filter_map(|instance| {
            graph
                .textures
                .iter()
                .find(|texture| {
                    texture.source == GraphTextureSource::PrecomputedBackdrop
                        && graph.passes.iter().any(|pass| {
                            pass.instance == *instance && pass.inputs.contains(&texture.id)
                        })
                })
                .map(|texture| CompiledPrecomputedBackdropConsumer {
                    instance: *instance,
                    texture: texture.id,
                })
        })
        .collect::<Vec<_>>();
    if consumers.len() != eligible_instances {
        return Ok(CompiledFrameExecutionVariants {
            exact,
            precomputed_graph: None,
            precomputed_backdrop: None,
            eligible_instances,
            checkpoint_dependency_pruning: EffectCheckpointDependencyPruningPlan::default(),
        });
    }
    let build_passes = 1 + usize::from(blur.passes) * 2;
    // With a shell consumer the backdrop is captured below every window;
    // window consumers stay correct there, as their demotion already rejects
    // any lower window overlapping them.
    let (baseline_anchor, baseline_scene_order, baseline_anchor_scope, baseline_visual_group) =
        match shell_point.filter(|_| uses_shell_point) {
            Some(point) => (
                point.anchor,
                point.scene_order,
                EffectAnchorScope::VisualGroup,
                Some(point.visual_group),
            ),
            None => (
                baseline.anchor,
                baseline.scene_order,
                baseline.anchor_scope,
                baseline.visual_group,
            ),
        };
    Ok(CompiledFrameExecutionVariants {
        exact,
        precomputed_graph,
        precomputed_backdrop: Some(CompiledPrecomputedBackdropPlan {
            baseline_instance: baseline.id,
            baseline_anchor,
            baseline_scene_order,
            baseline_anchor_scope,
            baseline_visual_group,
            consumers,
            capture_domain: output_bounds,
            blur,
            working_space: EffectWorkingSpace::LinearSrgb,
            build_passes,
        }),
        eligible_instances,
        checkpoint_dependency_pruning: EffectCheckpointDependencyPruningPlan::default(),
    })
}

fn precomputed_window_blur_instance(instance: &ResolvedEffectInstance) -> bool {
    instance.backdrop_reuse == crate::compositor::EffectBackdropReuse::PrecomputedWindowCandidate
        && matches!(instance.anchor, EffectAnchor::BeforeSurface(_))
        && instance.anchor_scope == EffectAnchorScope::VisualGroup
        && instance.visual_group.is_some()
        && instance.stable_backdrop_signature.is_none()
        && instance.frame_demand == EffectFrameDemand::OnDamage
}

/// How shell consumers of the shared below-window backdrop report damage.
#[derive(Clone, Copy)]
struct ShellConsumerDamage<'a> {
    consumers: &'a [EffectInstanceId],
    backdrop_static: bool,
}

impl ShellConsumerDamage<'_> {
    const NONE: ShellConsumerDamage<'static> = ShellConsumerDamage {
        consumers: &[],
        backdrop_static: false,
    };
}

fn precomputed_shell_blur_instance(instance: &ResolvedEffectInstance) -> bool {
    instance.backdrop_reuse == crate::compositor::EffectBackdropReuse::PrecomputedShellCandidate
        && matches!(instance.anchor, EffectAnchor::BeforeSurface(_))
        && instance.coverage.is_none()
        && instance.frame_demand == EffectFrameDemand::OnDamage
}

fn canonical_builtin_blur_spec(program: &ValidatedEffectProgram) -> Option<DualKawaseBlurSpec> {
    if program.program.id != builtin_background_blur_program_id()
        || program.program.nodes.len() != 4
        || program.program.frame_demand != EffectFrameDemand::OnDamage
        || !program.lowering.uses_backdrop
    {
        return None;
    }
    let [source, blur, color, noise] = program.program.nodes.as_slice() else {
        return None;
    };
    if !matches!(&source.kind, EffectNodeKind::Source(EffectSource::Backdrop))
        || !matches!(&blur.kind, EffectNodeKind::DualKawaseBlur(_))
        || !matches!(&color.kind, EffectNodeKind::ColorMatrix(_))
        || !matches!(&noise.kind, EffectNodeKind::Noise(_))
        || blur.inputs != [source.id]
        || color.inputs != [blur.id]
        || noise.inputs != [color.id]
        || program.program.output != noise.id
    {
        return None;
    }
    match &blur.kind {
        EffectNodeKind::DualKawaseBlur(spec) if spec.passes >= 1 => Some(*spec),
        _ => None,
    }
}

fn compile_frame_execution_graph(
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
    precomputed_consumers: &[EffectInstanceId],
    shared_blur: Option<DualKawaseBlurSpec>,
    shell_damage: ShellConsumerDamage<'_>,
    terminal_kawase_fusion: bool,
) -> Result<FrameExecutionPlan, RenderGraphCompileError> {
    #[cfg(test)]
    note_graph_compile();
    let visible_instance_count = scene
        .instances
        .iter()
        .filter(|instance| !instance.region.is_empty())
        .count();
    if visible_instance_count == 0 {
        return Ok(FrameExecutionPlan::LegacyScene);
    }

    let (mut builder, output_texture) = GraphBuilder::new(output_bounds)?;
    let mut final_damage = source_damage.clone();
    let mut checkpoints = Vec::<(GraphPassId, EffectRegion, EffectInstanceId)>::new();
    let mut compiled_instances = Vec::with_capacity(visible_instance_count);
    let mut region_representation_overflows = 0usize;
    let mut visible_clip_fallbacks = 0usize;

    for instance in scene
        .instances
        .iter()
        .filter(|instance| !instance.region.is_empty())
    {
        let program = registry
            .get(instance.program)
            .ok_or(RenderGraphCompileError::MissingProgram(instance.program))?;
        let mut effect_damage = plan_cached_effect_damage(
            instance.id.get(),
            program.aggregate_footprint,
            &instance.region,
            source_damage,
            output_bounds,
        );
        let stable_backdrop_signature = instance.stable_backdrop_signature.filter(|_| {
            program.lowering.uses_backdrop && !precomputed_consumers.contains(&instance.id)
        });
        if stable_backdrop_signature.is_some() {
            // Capture and blur the whole output: the blurred texture then
            // depends only on the backdrop, not on this window's size.
            effect_damage.capture_region = EffectRegion::from_rect(output_bounds);
        }
        if shell_damage.consumers.contains(&instance.id) {
            effect_damage.output_damage = if shell_damage.backdrop_static {
                // Its input is a cached texture that cannot change this frame,
                // so its output changes only where the scene below it is
                // redrawn, not wherever damage falls within the blur's reach.
                source_damage.intersect(&effect_damage.dependency_region)
            } else {
                // A new backdrop, or pixels last drawn by another path: redraw
                // the whole consumer once so no stale blur survives.
                effect_damage.dependency_region.clone()
            };
            effect_damage.output_clip_fallback = None;
        }
        if effect_damage.output_clip_fallback.is_some() {
            region_representation_overflows = region_representation_overflows.saturating_add(1);
            visible_clip_fallbacks = visible_clip_fallbacks.saturating_add(1);
        }
        final_damage = final_damage.union(&effect_damage.output_damage);
        let (dependencies, dependency_instances) = if program.lowering.uses_backdrop {
            if precomputed_consumers.contains(&instance.id) {
                (Vec::new(), Vec::new())
            } else {
                let mut dependencies = Vec::new();
                let mut dependency_instances = Vec::new();
                for (pass, region, instance_id) in &checkpoints {
                    #[cfg(test)]
                    note_checkpoint_intersection_check();
                    if region.intersects(&effect_damage.capture_region) {
                        dependencies.push(*pass);
                        dependency_instances.push(*instance_id);
                    }
                }
                (dependencies, dependency_instances)
            }
        } else {
            (Vec::new(), Vec::new())
        };
        let checkpoint = compile_instance(
            &mut builder,
            output_texture,
            instance,
            program,
            InstanceCompilePlan {
                capture_damage: &effect_damage.capture_region,
                output_damage: &effect_damage.output_damage,
                output_bounds,
                checkpoint_dependencies: &dependencies,
                output_clip_fallback: effect_damage.output_clip_fallback,
                precomputed_backdrop: precomputed_consumers.contains(&instance.id),
                shared_blur,
            },
        )?;
        compiled_instances.push(CompiledEffectInstance {
            id: instance.id,
            semantic_signature: stable_backdrop_signature.unwrap_or(instance.signature),
            sample_radius: (
                program.aggregate_footprint.sample_radius_x,
                program.aggregate_footprint.sample_radius_y,
            ),
            frame_demand: instance.frame_demand,
            output_influence_region: effect_damage.dependency_region.clone(),
            capture_region: effect_damage.capture_region,
            dependencies: dependency_instances,
        });
        checkpoints.push((checkpoint, effect_damage.dependency_region, instance.id));
    }

    fuse_compatible_local_stages(&mut builder);
    let terminal_fusion_stats =
        fuse_terminal_kawase_composites(&mut builder, terminal_kawase_fusion);
    rebuild_texture_lifetimes(&mut builder);
    let intermediate_textures = builder
        .textures
        .iter()
        .filter(|texture| texture.source == GraphTextureSource::Intermediate)
        .count();
    let peak_live_intermediates = peak_live_intermediates(&builder.passes, &builder.textures);
    let stats = RenderGraphCompileStats {
        effect_instances: visible_instance_count,
        passes: builder.passes.len(),
        textures: builder.textures.len(),
        intermediate_textures,
        peak_live_intermediates,
        region_representation_overflows,
        visible_clip_fallbacks,
        work_region_bbox_coalesces: 0,
        terminal_blur_fusion_candidates: terminal_fusion_stats.candidates,
        terminal_blur_fusions: terminal_fusion_stats.fusions,
        terminal_blur_passes_elided: terminal_fusion_stats.passes_elided,
    };
    Ok(FrameExecutionPlan::EffectGraph(CompiledFrameGraph {
        passes: builder.passes,
        textures: builder.textures,
        instances: compiled_instances,
        final_damage,
        stats,
    }))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn builtin_blur_slider_spans_the_reach_of_its_depth() {
    // Full blur at the default depth is unchanged: three levels at radius 4.
    assert_eq!(builtin_material_blur_depth(1.0, 3), (3, 4.0));
    // Every depth shares the same light end; more passes only extend the heavy end.
    for passes in 2..=6 {
        assert_eq!(builtin_material_blur_depth(0.0, passes), (2, 1.5));
        assert!(
            builtin_material_blur_sigma(1.0, passes) > builtin_material_blur_sigma(1.0, passes - 1)
        );
        assert_eq!(builtin_material_blur_depth(1.0, passes), (passes, 4.0));
    }
    // Sigma grows monotonically with the slider, the depth never exceeds the
    // configured maximum and the radius stays in the artifact-free band.
    for passes in 1..=6 {
        let mut previous = 0.0;
        for step in 0..=100 {
            let blur = step as f32 / 100.0;
            let sigma = builtin_material_blur_sigma(blur, passes);
            let (depth, radius) = builtin_material_blur_depth(blur, passes);
            assert!(sigma >= previous);
            previous = sigma;
            assert!(depth <= passes);
            let floor = if passes == 1 { 0.7 } else { 1.5 };
            assert!((floor..=4.0).contains(&radius));
        }
    }
    // A one-level material reaches down to about one pixel of blur.
    let (depth, radius) = builtin_material_blur_depth(0.0, 1);
    assert_eq!((depth, radius), (1, 0.7));
    assert!((builtin_material_blur_sigma(0.0, 1) - 1.0).abs() < 0.02);
}
