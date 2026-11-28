use std::{fmt::Write as _, num::NonZeroU16, sync::Arc};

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

pub fn builtin_background_blur_program_id() -> EffectProgramId {
    EffectProgramId::new(BUILTIN_EFFECT_PROGRAM_ID).expect("builtin effect program id is non-zero")
}

pub fn builtin_background_blur_program() -> ValidatedEffectProgram {
    builtin_background_material_program(
        crate::material::MaterialConfiguration::default()
            .effective()
            .expect("built-in material configuration validates"),
    )
}

pub(crate) const LAUNCHPAD_BLUR_LEVELS: std::ops::RangeInclusive<u8> = 1..=6;

pub(crate) fn launchpad_blur_program_id(level: u8) -> Option<EffectProgramId> {
    if !LAUNCHPAD_BLUR_LEVELS.contains(&level) {
        return None;
    }
    EffectProgramId::new(u64::MAX - u64::from(level))
}

pub(crate) fn launchpad_blur_program(level: u8) -> ValidatedEffectProgram {
    let mut program = builtin_background_material_program(crate::material::EffectiveMaterial {
        blur: 0.8,
        blur_passes: level,
        saturation: 1.0,
        noise: 0.0,
    })
    .program;
    program.id = launchpad_blur_program_id(level).expect("valid Launchpad blur level");
    validate_effect_program(program).expect("built-in Launchpad blur must validate")
}

/// Dual Kawase depth of the builtin background material when the material
/// configuration does not override it.
pub const BUILTIN_MATERIAL_BLUR_PASSES: u8 = crate::material::DEFAULT_MATERIAL_BLUR_PASSES;

/// Blur sigma, in output pixels, produced per unit of Kawase radius at depth
/// one (measured: depth 2/3/4 at radius 4 give 11.0/22.6/45.5 px).
const KAWASE_SIGMA_PER_RADIUS_LEVEL: f32 = 0.71;
/// Radius at which the blur steps down to a shallower level. Deeper levels at
/// a small radius are smoother than shallow levels at a large one, so a level
/// only runs between this and half of it.
const KAWASE_LEVEL_SWITCH_RADIUS: f32 = 3.0;
/// Smallest radius before the five-tap downsample degenerates into visible
/// position-dependent sampling.
const KAWASE_MIN_RADIUS: f32 = 1.5;
/// Largest radius before taps skip texels and the kernel turns non-monotone.
const KAWASE_MAX_RADIUS: f32 = 4.0;

/// Blur sigma (output pixels) the builtin material reaches at `blur` with at
/// most `max_passes` levels. The slider spans, on a log scale, from a light
/// two-level blur to the full size `max_passes` can reach, so every depth
/// keeps the same light end and more passes only extend the heavy end.
pub fn builtin_material_blur_sigma(blur: f32, max_passes: u8) -> f32 {
    let max_passes = max_passes.max(1);
    let min_passes = max_passes.min(2);
    let level = |passes: u8| KAWASE_SIGMA_PER_RADIUS_LEVEL * f32::from(1u16 << passes);
    let lightest = level(min_passes) * KAWASE_MIN_RADIUS;
    let heaviest = level(max_passes) * KAWASE_MAX_RADIUS;
    lightest * (heaviest / lightest).powf(blur.clamp(0.0, 1.0))
}

/// Kawase depth and radius the builtin material uses at `blur` with at most
/// `max_passes` levels: the shallowest level whose radius stays at or below
/// [`KAWASE_LEVEL_SWITCH_RADIUS`] (the deepest level runs up to
/// [`KAWASE_MAX_RADIUS`]).
pub fn builtin_material_blur_depth(blur: f32, max_passes: u8) -> (u8, f32) {
    let max_passes = max_passes.max(1);
    let min_passes = max_passes.min(2);
    let sigma = builtin_material_blur_sigma(blur, max_passes);
    let level = |passes: u8| KAWASE_SIGMA_PER_RADIUS_LEVEL * f32::from(1u16 << passes);
    let passes = (min_passes..max_passes)
        .find(|&passes| sigma <= level(passes) * KAWASE_LEVEL_SWITCH_RADIUS + 1.0e-3)
        .unwrap_or(max_passes);
    let radius = (sigma / level(passes)).clamp(KAWASE_MIN_RADIUS, KAWASE_MAX_RADIUS);
    (passes, radius)
}

/// Construct the one canonical background material graph from the compositor's
/// semantic snapshot. Radius and stage details remain Typhon-owned renderer policy.
pub fn builtin_background_material_program(
    material: crate::material::EffectiveMaterial,
) -> ValidatedEffectProgram {
    builtin_background_material_program_with_passes(material, material.blur_passes)
}

/// The builtin material graph with an explicit maximum Kawase depth in place
/// of the material's own. Fixtures whose geometry is tuned to a particular
/// sampling footprint pin their depth this way.
pub fn builtin_background_material_program_with_passes(
    material: crate::material::EffectiveMaterial,
    max_passes: u8,
) -> ValidatedEffectProgram {
    let source = EffectNodeId::new(1).expect("builtin source node id is non-zero");
    let blur = EffectNodeId::new(2).expect("builtin blur node id is non-zero");
    let saturation = EffectNodeId::new(3).expect("builtin saturation node id is non-zero");
    let noise = EffectNodeId::new(4).expect("builtin noise node id is non-zero");
    // Renderer-specific depth and radius are deliberately derived here, behind
    // the Typhon material boundary. Public controls stay normalized and
    // renderer-neutral. The radius is in half-texel units (the Dual Kawase
    // half-pixel convention) and kept within 1.5..=4: larger offsets alias
    // into blocky grid artifacts, so blur size comes from depth instead.
    let (passes, radius) = builtin_material_blur_depth(material.blur, max_passes);
    let saturation_factor = material.saturation;
    let desaturation = 1.0 - saturation_factor;
    let red_luminance = 0.2126 * desaturation;
    let green_luminance = 0.7152 * desaturation;
    let blue_luminance = 0.0722 * desaturation;
    let color_matrix = ColorMatrixSpec {
        matrix: [
            red_luminance + saturation_factor,
            red_luminance,
            red_luminance,
            0.0,
            green_luminance,
            green_luminance + saturation_factor,
            green_luminance,
            0.0,
            blue_luminance,
            blue_luminance,
            blue_luminance + saturation_factor,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ],
        bias: [0.0; 4],
    };
    validate_effect_program(EffectProgram {
        id: builtin_background_blur_program_id(),
        nodes: vec![
            EffectNode::source(source, EffectSource::Backdrop),
            EffectNode::dual_kawase(
                blur,
                source,
                DualKawaseBlurSpec::new(radius, passes, 1.0)
                    .expect("builtin blur specification must validate"),
            ),
            EffectNode::color_matrix(saturation, blur, color_matrix)
                .expect("builtin material saturation validates"),
            EffectNode::noise(
                noise,
                saturation,
                NoiseSpec::new(NoiseKind::Hash, material.noise * 0.08)
                    .expect("builtin material noise validates"),
            ),
        ],
        output: noise,
        working_space: EffectWorkingSpace::LinearSrgb,
        alpha_mode: EffectAlphaMode::Opaque,
        outsets: EffectOutsets::ZERO,
        frame_demand: EffectFrameDemand::OnDamage,
        failure_policy: EffectFailurePolicy::Passthrough,
    })
    .expect("builtin background blur program must validate")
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

fn div_round_up(numerator: u128, denominator: u128) -> u128 {
    numerator.saturating_add(denominator.saturating_sub(1)) / denominator
}

fn logical_edge_to_physical(
    local: u32,
    physical_size: u32,
    logical_size: u32,
    round_up: bool,
) -> u32 {
    let numerator = u128::from(local) * u128::from(physical_size);
    let denominator = u128::from(logical_size);
    let value = if round_up {
        div_round_up(numerator, denominator)
    } else {
        numerator / denominator
    };
    u32::try_from(value).expect("graph texture coverage fits its physical dimension")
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
        left: logical_edge_to_physical(local_left, texture.width, texture.domain.width, false),
        top: logical_edge_to_physical(local_top, texture.height, texture.domain.height, false),
        right: logical_edge_to_physical(local_right, texture.width, texture.domain.width, true),
        bottom: logical_edge_to_physical(local_bottom, texture.height, texture.domain.height, true),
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EffectDemandPlanStats {
    pub repair_rect_count: usize,
    /// Conservative instance-level edges recorded at graph compilation.
    pub dependency_edge_count: usize,
    /// Legacy instance-edge propagations; regional mode mirrors its causal propagation count.
    pub dependency_propagations: usize,
    /// SceneCapture checkpoint edges visited by the regional planner.
    pub causal_dependency_edges_considered: usize,
    /// Checkpoint edges that propagated a non-empty SceneCapture region.
    pub causal_dependency_propagations: usize,
    /// Checkpoint edges whose influence region missed the demanded capture.
    pub causal_dependency_pruned_empty: usize,
    pub max_instance_region_rect_count: usize,
    pub region_representation_overflows: usize,
    pub visible_clip_fallbacks: usize,
    pub work_region_bbox_coalesces: usize,
    pub conservative_full: bool,
    pub pass_count_selected: usize,
    pub partial_pass_count: usize,
    pub full_domain_pass_count: usize,
    /// Ordinary texture producer edges that propagated non-empty regions.
    pub pass_dependency_propagations: usize,
    pub max_pass_region_rect_count: usize,
    pub pass_conservative_fallbacks: usize,
    /// Planner selected for this frame, including a regional request that fell back.
    pub planner_policy: EffectDemandPlannerPolicy,
    /// True when regional planning failed and this frame ran through legacy planning.
    pub regional_fallback: bool,
    /// Stable token for the first reason regional planning fell back.
    pub regional_fallback_reason: EffectDemandRegionalFallbackReason,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectInstanceExecutionDemand {
    pub id: EffectInstanceId,
    /// Direct output from the current presentation repair intersected with
    /// this instance's output influence, before dependency propagation. If the
    /// bounded intersection overflows, this retains its conservative clip.
    pub presentation_output_region: EffectRegion,
    /// Output this instance must produce, including dependency-propagated work.
    pub output_region: EffectRegion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EffectVisibleClipFallback {
    pub instance: EffectInstanceId,
    pub pass: Option<GraphPassId>,
    pub input_rect_count: usize,
    pub clip_rect_count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectPassExecutionDemand {
    pub id: GraphPassId,
    pub output_region: EffectRegion,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectExecutionDemand {
    pub instances: Vec<EffectInstanceExecutionDemand>,
    /// Internal execution-work envelope containing selected output and
    /// required capture work. This is not presentation damage.
    pub execution_region: EffectRegion,
    pub passes: Vec<EffectPassExecutionDemand>,
    pub visible_clip_fallbacks: Vec<EffectVisibleClipFallback>,
    pub(crate) conservative_full: bool,
    conservative_instances: Vec<EffectInstanceId>,
    plan_stats: EffectDemandPlanStats,
}

impl EffectExecutionDemand {
    pub fn new(
        instances: Vec<EffectInstanceExecutionDemand>,
        execution_region: EffectRegion,
    ) -> Self {
        Self {
            instances,
            execution_region,
            passes: Vec::new(),
            visible_clip_fallbacks: Vec::new(),
            conservative_full: false,
            conservative_instances: Vec::new(),
            plan_stats: EffectDemandPlanStats::default(),
        }
    }

    pub fn contains(&self, id: EffectInstanceId) -> bool {
        self.instances.iter().any(|instance| instance.id == id)
    }

    pub fn is_conservative_full(&self) -> bool {
        self.conservative_full
    }

    pub fn output_region(&self, id: EffectInstanceId) -> Option<&EffectRegion> {
        self.instances
            .iter()
            .find(|instance| instance.id == id)
            .map(|instance| &instance.output_region)
    }

    pub fn pass_output_region(&self, id: GraphPassId) -> Option<&EffectRegion> {
        self.passes
            .iter()
            .find(|pass| pass.id == id)
            .map(|pass| &pass.output_region)
    }

    pub fn has_pass_plan(&self) -> bool {
        !self.passes.is_empty()
    }

    pub fn instance_is_conservative_full(&self, id: EffectInstanceId) -> bool {
        self.conservative_instances.contains(&id)
    }

    pub fn plan_stats(&self) -> EffectDemandPlanStats {
        self.plan_stats
    }

    pub fn visible_clip_fallbacks(&self) -> &[EffectVisibleClipFallback] {
        &self.visible_clip_fallbacks
    }
}

fn all_visible_instances_with_output_regions(
    graph: &CompiledFrameGraph,
    repair_rect_count: usize,
) -> EffectExecutionDemand {
    let mut execution_region = EffectRegion::empty();
    let mut max_instance_region_rect_count = 0;
    let mut work_region_bbox_coalesces = graph.stats.work_region_bbox_coalesces;
    let instances = graph
        .instances
        .iter()
        .map(|instance| {
            let output_region = instance.output_influence_region.clone();
            max_instance_region_rect_count =
                max_instance_region_rect_count.max(output_region.rects().len());
            let (next_execution_region, coalesced) =
                execution_region.union_with_diagnostics(&output_region);
            execution_region = next_execution_region;
            if coalesced {
                work_region_bbox_coalesces = work_region_bbox_coalesces.saturating_add(1);
            }
            if !instance.dependencies.is_empty() {
                let (next_execution_region, coalesced) =
                    execution_region.union_with_diagnostics(&instance.capture_region);
                execution_region = next_execution_region;
                if coalesced {
                    work_region_bbox_coalesces = work_region_bbox_coalesces.saturating_add(1);
                }
            }
            EffectInstanceExecutionDemand {
                id: instance.id,
                presentation_output_region: output_region.clone(),
                output_region,
            }
        })
        .collect::<Vec<_>>();
    let passes = conservative_pass_demands(graph, &instances);
    let mut demand = EffectExecutionDemand {
        instances,
        execution_region,
        passes,
        visible_clip_fallbacks: Vec::new(),
        conservative_full: true,
        conservative_instances: Vec::new(),
        plan_stats: EffectDemandPlanStats {
            repair_rect_count,
            dependency_edge_count: dependency_edge_count(graph),
            dependency_propagations: 0,
            max_instance_region_rect_count,
            region_representation_overflows: graph.stats.region_representation_overflows,
            visible_clip_fallbacks: graph.stats.visible_clip_fallbacks,
            work_region_bbox_coalesces,
            conservative_full: true,
            ..EffectDemandPlanStats::default()
        },
    };
    update_pass_plan_stats(
        graph,
        &demand.passes,
        &demand.conservative_instances,
        &mut demand.plan_stats,
    );
    demand
}

pub(crate) fn unique_instance_index(
    graph: &CompiledFrameGraph,
    id: EffectInstanceId,
) -> Option<usize> {
    let mut found = None;
    for (index, instance) in graph.instances.iter().enumerate() {
        if instance.id != id {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(index);
    }
    found
}

/// The decision that made effect execution demand conservative.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EffectDemandConservativeCause {
    #[default]
    None,
    CallerConservativeFull,
    RepairRegionUnrepresentable,
    GraphMetadataIncomplete,
    DependencyLookupFailed,
}

impl EffectDemandConservativeCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::CallerConservativeFull => "caller_conservative_full",
            Self::RepairRegionUnrepresentable => "repair_region_unrepresentable",
            Self::GraphMetadataIncomplete => "graph_metadata_incomplete",
            Self::DependencyLookupFailed => "dependency_lookup_failed",
        }
    }
}

/// The first incomplete execution-metadata invariant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphExecutionMetadataIssueKind {
    InstanceIdNotUnique,
    DependencyMissingOrNotUnique,
    DependencyNotEarlier,
    PassInstanceMissingOrNotUnique,
    PassTextureMissing,
}

impl GraphExecutionMetadataIssueKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InstanceIdNotUnique => "instance_id_not_unique",
            Self::DependencyMissingOrNotUnique => "dependency_missing_or_not_unique",
            Self::DependencyNotEarlier => "dependency_not_earlier",
            Self::PassInstanceMissingOrNotUnique => "pass_instance_missing_or_not_unique",
            Self::PassTextureMissing => "pass_texture_missing",
        }
    }
}

/// A bounded snapshot of the first incomplete execution-metadata invariant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphExecutionMetadataIssue {
    /// The failed invariant kind.
    pub kind: GraphExecutionMetadataIssueKind,
    /// Effect instance associated with the failure, if any.
    pub instance_id: Option<EffectInstanceId>,
    /// Dependency associated with the failure, if any.
    pub dependency_id: Option<EffectInstanceId>,
    /// Render pass associated with the failure, if any.
    pub pass_id: Option<GraphPassId>,
    /// Texture associated with the failure, if any.
    pub texture_id: Option<GraphTextureId>,
}

/// Optional diagnostic evidence for effect execution demand planning.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EffectExecutionDemandDiagnostics {
    /// The conservative demand cause, or `None` when demand stayed selective.
    pub cause: EffectDemandConservativeCause,
    /// The first graph metadata issue when the graph failed preflight.
    pub metadata_issue: Option<GraphExecutionMetadataIssue>,
    pub planner_policy: EffectDemandPlannerPolicy,
    pub regional_fallback: bool,
    pub regional_fallback_reason: EffectDemandRegionalFallbackReason,
}

fn dependency_edge_count(graph: &CompiledFrameGraph) -> usize {
    graph.instances.iter().fold(0, |count, instance| {
        count.saturating_add(instance.dependencies.len())
    })
}

pub fn plan_effect_execution_demand(
    graph: &CompiledFrameGraph,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
) -> EffectExecutionDemand {
    plan_effect_execution_demand_with_kawase_mode(
        graph,
        repair_region,
        caller_conservative_full,
        false,
    )
}

pub fn plan_effect_execution_demand_with_kawase_mode(
    graph: &CompiledFrameGraph,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
    full_kawase: bool,
) -> EffectExecutionDemand {
    plan_effect_execution_demand_with_kawase_mode_observing(
        graph,
        repair_region,
        caller_conservative_full,
        full_kawase,
        None,
    )
}

/// Plans demand using the configured policy and returns fallback diagnostics.
pub fn plan_effect_execution_demand_with_diagnostics(
    graph: &CompiledFrameGraph,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
    full_kawase: bool,
) -> (EffectExecutionDemand, EffectExecutionDemandDiagnostics) {
    let mut diagnostics = EffectExecutionDemandDiagnostics::default();
    let demand = plan_effect_execution_demand_with_kawase_mode_observing(
        graph,
        repair_region,
        caller_conservative_full,
        full_kawase,
        Some(&mut diagnostics),
    );
    (demand, diagnostics)
}

fn plan_effect_execution_demand_with_kawase_mode_observing(
    graph: &CompiledFrameGraph,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
    full_kawase: bool,
    diagnostics: Option<&mut EffectExecutionDemandDiagnostics>,
) -> EffectExecutionDemand {
    plan_effect_execution_demand_with_policy_observing(
        graph,
        repair_region,
        caller_conservative_full,
        full_kawase,
        configured_effect_demand_planner_policy(),
        diagnostics,
    )
}

/// Plans effect demand using an explicit policy, allowing deterministic A/B
/// comparisons without mutating the process environment.
pub fn plan_effect_execution_demand_with_policy(
    graph: &CompiledFrameGraph,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
    full_kawase: bool,
    policy: EffectDemandPlannerPolicy,
) -> EffectExecutionDemand {
    plan_effect_execution_demand_with_policy_observing(
        graph,
        repair_region,
        caller_conservative_full,
        full_kawase,
        policy,
        None,
    )
}

/// Explicit-policy planner with stable fallback diagnostics.
pub fn plan_effect_execution_demand_with_policy_and_diagnostics(
    graph: &CompiledFrameGraph,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
    full_kawase: bool,
    policy: EffectDemandPlannerPolicy,
) -> (EffectExecutionDemand, EffectExecutionDemandDiagnostics) {
    let mut diagnostics = EffectExecutionDemandDiagnostics::default();
    let demand = plan_effect_execution_demand_with_policy_observing(
        graph,
        repair_region,
        caller_conservative_full,
        full_kawase,
        policy,
        Some(&mut diagnostics),
    );
    (demand, diagnostics)
}

fn plan_effect_execution_demand_with_policy_observing(
    graph: &CompiledFrameGraph,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
    full_kawase: bool,
    policy: EffectDemandPlannerPolicy,
    mut diagnostics: Option<&mut EffectExecutionDemandDiagnostics>,
) -> EffectExecutionDemand {
    if let Some(diagnostics) = diagnostics.as_deref_mut() {
        diagnostics.planner_policy = policy;
    }

    if policy == EffectDemandPlannerPolicy::Legacy {
        let mut demand = plan_effect_execution_demand_legacy(
            graph,
            repair_region,
            caller_conservative_full,
            full_kawase,
            diagnostics.as_deref_mut(),
        );
        demand.plan_stats.planner_policy = policy;
        return demand;
    }

    match plan_regional_effect_demand(graph, repair_region, caller_conservative_full, full_kawase) {
        Ok(regional) => {
            let instances = graph
                .instances
                .iter()
                .enumerate()
                .filter_map(|(index, instance)| {
                    let output_region =
                        regional.pass_regions[regional.final_pass_indices[index]].clone();
                    (!output_region.is_empty()).then(|| EffectInstanceExecutionDemand {
                        id: instance.id,
                        presentation_output_region: regional.presentation_output_regions[index]
                            .clone(),
                        output_region,
                    })
                })
                .collect();
            let mut demand = EffectExecutionDemand::new(instances, regional.execution_region);
            demand.passes = regional.passes;
            demand.visible_clip_fallbacks = regional.visible_clip_fallbacks;
            demand.plan_stats = regional.plan_stats;
            demand.plan_stats.planner_policy = policy;
            update_pass_plan_stats(
                graph,
                &demand.passes,
                &demand.conservative_instances,
                &mut demand.plan_stats,
            );
            if let Some(diagnostics) = diagnostics.as_deref_mut() {
                diagnostics.planner_policy = policy;
            }
            demand
        }
        Err(reason) => {
            let metadata_issue = graph_execution_metadata_issue(graph);
            let mut demand = plan_effect_execution_demand_legacy(
                graph,
                repair_region,
                caller_conservative_full,
                full_kawase,
                diagnostics.as_deref_mut(),
            );
            demand.plan_stats.planner_policy = policy;
            demand.plan_stats.regional_fallback = true;
            demand.plan_stats.regional_fallback_reason = reason;
            if let Some(diagnostics) = diagnostics.as_deref_mut() {
                diagnostics.planner_policy = policy;
                diagnostics.regional_fallback = true;
                diagnostics.regional_fallback_reason = reason;
                diagnostics.metadata_issue = diagnostics.metadata_issue.or(metadata_issue);
                if diagnostics.cause == EffectDemandConservativeCause::None {
                    diagnostics.cause = regional_fallback_cause(reason);
                }
            }
            demand
        }
    }
}

fn regional_fallback_cause(
    reason: EffectDemandRegionalFallbackReason,
) -> EffectDemandConservativeCause {
    match reason {
        EffectDemandRegionalFallbackReason::CallerConservativeFull => {
            EffectDemandConservativeCause::CallerConservativeFull
        }
        EffectDemandRegionalFallbackReason::RepairRegionUnrepresentable => {
            EffectDemandConservativeCause::RepairRegionUnrepresentable
        }
        EffectDemandRegionalFallbackReason::PassLookupFailed
        | EffectDemandRegionalFallbackReason::DependencyOrderingInvalid => {
            EffectDemandConservativeCause::DependencyLookupFailed
        }
        EffectDemandRegionalFallbackReason::None
        | EffectDemandRegionalFallbackReason::GraphMetadataIncomplete
        | EffectDemandRegionalFallbackReason::FinalPassMissing
        | EffectDemandRegionalFallbackReason::TextureLookupFailed
        | EffectDemandRegionalFallbackReason::TextureProducerAmbiguous
        | EffectDemandRegionalFallbackReason::RequiredInputRegionUnavailable
        | EffectDemandRegionalFallbackReason::RegionOutsideDomain => {
            EffectDemandConservativeCause::GraphMetadataIncomplete
        }
    }
}

fn plan_effect_execution_demand_legacy(
    graph: &CompiledFrameGraph,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
    full_kawase: bool,
    mut diagnostics: Option<&mut EffectExecutionDemandDiagnostics>,
) -> EffectExecutionDemand {
    let repair_rect_count = repair_region.rects().len();
    if caller_conservative_full {
        if let Some(diagnostics) = diagnostics.as_deref_mut() {
            diagnostics.cause = EffectDemandConservativeCause::CallerConservativeFull;
        }
        return all_visible_instances_with_output_regions(graph, repair_rect_count);
    }
    if !repair_region.is_empty() && repair_region.bounding_rect().is_none() {
        if let Some(diagnostics) = diagnostics.as_deref_mut() {
            diagnostics.cause = EffectDemandConservativeCause::RepairRegionUnrepresentable;
        }
        return all_visible_instances_with_output_regions(graph, repair_rect_count);
    }
    if let Some(issue) = graph_execution_metadata_issue(graph) {
        if let Some(diagnostics) = diagnostics.as_deref_mut() {
            diagnostics.cause = EffectDemandConservativeCause::GraphMetadataIncomplete;
            diagnostics.metadata_issue = Some(issue);
        }
        return all_visible_instances_with_output_regions(graph, repair_rect_count);
    }

    let mut presentation_output_regions = vec![EffectRegion::empty(); graph.instances.len()];
    let mut output_regions = vec![None; graph.instances.len()];
    let mut max_instance_region_rect_count = 0;
    let mut region_representation_overflows = graph.stats.region_representation_overflows;
    let mut visible_clip_fallback_count = graph.stats.visible_clip_fallbacks;
    let mut work_region_bbox_coalesces = graph.stats.work_region_bbox_coalesces;
    let mut visible_clip_fallback_details = Vec::new();
    for (index, instance) in graph.instances.iter().enumerate() {
        let direct_result =
            repair_region.intersect_bounded_within_result(&instance.output_influence_region);
        if direct_result.overflowed {
            region_representation_overflows = region_representation_overflows.saturating_add(1);
            visible_clip_fallback_count = visible_clip_fallback_count.saturating_add(1);
            visible_clip_fallback_details.push(EffectVisibleClipFallback {
                instance: instance.id,
                pass: None,
                input_rect_count: direct_result.input_rect_count,
                clip_rect_count: direct_result.clip_rect_count,
            });
        }
        let direct = direct_result.region;
        if !direct.is_empty() {
            max_instance_region_rect_count =
                max_instance_region_rect_count.max(direct.rects().len());
            presentation_output_regions[index] = direct.clone();
            output_regions[index] = Some(direct);
        }
    }

    // Backdrop dependencies are compiled from checkpoints already seen for
    // earlier instances. Reverse traversal therefore sees each consumer's
    // final demand before propagating it to an earlier dependency. Each edge
    // is visited once; structural region equality is not a convergence test.
    let mut dependency_propagations: usize = 0;
    for consumer_index in (0..graph.instances.len()).rev() {
        let consumer = &graph.instances[consumer_index];
        if output_regions[consumer_index].is_none() {
            continue;
        }
        for dependency_id in &consumer.dependencies {
            let Some(dependency_index) = unique_instance_index(graph, *dependency_id) else {
                if let Some(diagnostics) = diagnostics.as_deref_mut() {
                    diagnostics.cause = EffectDemandConservativeCause::DependencyLookupFailed;
                }
                return all_visible_instances_with_output_regions(graph, repair_rect_count);
            };
            let dependency = &graph.instances[dependency_index];
            let required_result = consumer
                .capture_region
                .intersect_bounded_within_result(&dependency.output_influence_region);
            if required_result.overflowed {
                region_representation_overflows = region_representation_overflows.saturating_add(1);
                visible_clip_fallback_count = visible_clip_fallback_count.saturating_add(1);
                visible_clip_fallback_details.push(EffectVisibleClipFallback {
                    instance: dependency.id,
                    pass: None,
                    input_rect_count: required_result.input_rect_count,
                    clip_rect_count: required_result.clip_rect_count,
                });
            }
            let required = required_result.region;
            if required.is_empty() {
                continue;
            }
            dependency_propagations = dependency_propagations.saturating_add(1);
            let next_candidate = output_regions[dependency_index]
                .as_ref()
                .map_or_else(|| required.clone(), |existing| existing.union(&required));
            let next_result =
                next_candidate.intersect_bounded_within_result(&dependency.output_influence_region);
            if next_result.overflowed {
                region_representation_overflows = region_representation_overflows.saturating_add(1);
                visible_clip_fallback_count = visible_clip_fallback_count.saturating_add(1);
                visible_clip_fallback_details.push(EffectVisibleClipFallback {
                    instance: dependency.id,
                    pass: None,
                    input_rect_count: next_result.input_rect_count,
                    clip_rect_count: next_result.clip_rect_count,
                });
            }
            let next = next_result.region;
            max_instance_region_rect_count = max_instance_region_rect_count.max(next.rects().len());
            output_regions[dependency_index] = Some(next);
        }
    }

    let mut execution_region = EffectRegion::empty();
    let instances = output_regions
        .into_iter()
        .enumerate()
        .filter_map(|(index, output_region)| {
            output_region.map(|output_region| {
                let instance = &graph.instances[index];
                let (next_execution_region, coalesced) =
                    execution_region.union_with_diagnostics(&output_region);
                execution_region = next_execution_region;
                if coalesced {
                    work_region_bbox_coalesces = work_region_bbox_coalesces.saturating_add(1);
                }
                if !instance.dependencies.is_empty() {
                    let (next_execution_region, coalesced) =
                        execution_region.union_with_diagnostics(&instance.capture_region);
                    execution_region = next_execution_region;
                    if coalesced {
                        work_region_bbox_coalesces = work_region_bbox_coalesces.saturating_add(1);
                    }
                }
                EffectInstanceExecutionDemand {
                    id: graph.instances[index].id,
                    presentation_output_region: presentation_output_regions[index].clone(),
                    output_region,
                }
            })
        })
        .collect();
    let mut demand = EffectExecutionDemand {
        instances,
        execution_region,
        passes: Vec::new(),
        visible_clip_fallbacks: visible_clip_fallback_details,
        conservative_full: false,
        conservative_instances: Vec::new(),
        plan_stats: EffectDemandPlanStats {
            repair_rect_count,
            dependency_edge_count: dependency_edge_count(graph),
            dependency_propagations,
            max_instance_region_rect_count,
            region_representation_overflows,
            visible_clip_fallbacks: visible_clip_fallback_count,
            work_region_bbox_coalesces,
            conservative_full: false,
            ..EffectDemandPlanStats::default()
        },
    };
    plan_effect_pass_execution_demand(graph, &mut demand, full_kawase);
    demand
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct TextureProducer {
    pub(crate) pass_index: Option<usize>,
    pub(crate) valid: bool,
}

pub(crate) fn full_pass_region(
    graph: &CompiledFrameGraph,
    pass: &CompiledRenderPass,
) -> EffectRegion {
    pass.output
        .and_then(|output| graph.textures.iter().find(|texture| texture.id == output))
        .map_or_else(EffectRegion::empty, |texture| {
            EffectRegion::from_rect(texture.domain)
        })
}

fn conservative_pass_region(
    graph: &CompiledFrameGraph,
    pass: &CompiledRenderPass,
    output_region: Option<&EffectRegion>,
) -> EffectRegion {
    if matches!(
        pass.kind,
        RenderPassKind::Composite | RenderPassKind::OutputPostProcess
    ) {
        let Some(output_region) = output_region else {
            return full_pass_region(graph, pass);
        };
        let authoritative = graph
            .instances
            .iter()
            .find(|instance| instance.id == pass.instance)
            .map_or(output_region, |instance| &instance.output_influence_region);
        let constrained = pass.damage.union(output_region);
        return pass
            .output
            .and_then(|output| graph_texture_index(graph, output))
            .map_or_else(
                || constrained.intersect_bounded_within(authoritative),
                |output_index| {
                    constrained
                        .intersect_bounded_within(authoritative)
                        .intersect_rect(graph.textures[output_index].domain)
                },
            );
    }
    full_pass_region(graph, pass)
}

fn conservative_pass_demands(
    graph: &CompiledFrameGraph,
    instances: &[EffectInstanceExecutionDemand],
) -> Vec<EffectPassExecutionDemand> {
    graph
        .passes
        .iter()
        .map(|pass| EffectPassExecutionDemand {
            id: pass.id,
            output_region: conservative_pass_region(
                graph,
                pass,
                instances
                    .iter()
                    .find(|instance| instance.id == pass.instance)
                    .map(|instance| &instance.output_region),
            ),
        })
        .collect()
}

pub(crate) fn graph_texture_index(graph: &CompiledFrameGraph, id: GraphTextureId) -> Option<usize> {
    let mut found = None;
    for (index, texture) in graph.textures.iter().enumerate() {
        if texture.id != id {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(index);
    }
    found
}

pub(crate) fn texture_producers(graph: &CompiledFrameGraph) -> Vec<TextureProducer> {
    graph
        .textures
        .iter()
        .map(|texture| {
            if matches!(
                texture.source,
                GraphTextureSource::Output
                    | GraphTextureSource::PrecomputedBackdrop
                    | GraphTextureSource::Static(_)
            ) {
                return TextureProducer {
                    pass_index: None,
                    valid: true,
                };
            }
            let mut producer = None;
            let mut valid = true;
            for (pass_index, pass) in graph.passes.iter().enumerate() {
                if pass.output != Some(texture.id) {
                    continue;
                }
                if producer.replace(pass_index).is_some() {
                    valid = false;
                }
            }
            if producer.is_none() {
                valid = false;
            }
            TextureProducer {
                pass_index: producer,
                valid,
            }
        })
        .collect()
}

fn instance_is_selected(demand: &EffectExecutionDemand, instance: EffectInstanceId) -> bool {
    demand.contains(instance)
}

fn mark_instance_conservative(
    demand: &EffectExecutionDemand,
    fallbacks: &mut Vec<EffectInstanceId>,
    instance: EffectInstanceId,
) {
    if instance_is_selected(demand, instance) && !fallbacks.contains(&instance) {
        fallbacks.push(instance);
    }
}

fn pass_input_sampling_radius(pass: &CompiledRenderPass) -> Option<(f64, f64, bool, bool)> {
    match pass.kind {
        RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample => {
            let radius = pass.blur_radius?;
            if !radius.is_finite() || radius.is_sign_negative() {
                return None;
            }
            Some((f64::from(radius), f64::from(radius), false, true))
        }
        RenderPassKind::NormalizeInput => Some((0.0, 0.0, true, true)),
        RenderPassKind::Composite => Some((0.0, 0.0, true, true)),
        RenderPassKind::OutputPostProcess => Some((0.0, 0.0, true, true)),
        RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture => {
            Some((0.0, 0.0, false, false))
        }
        RenderPassKind::Fragment | RenderPassKind::Blend | RenderPassKind::Mask => {
            let (radius_x, radius_y) = match pass.stage.as_ref() {
                Some(EffectNodeKind::CustomFragment(spec)) => (
                    spec.declared_footprint.sample_radius_x,
                    spec.declared_footprint.sample_radius_y,
                ),
                _ => (0, 0),
            };
            Some((f64::from(radius_x), f64::from(radius_y), false, false))
        }
    }
}

fn physical_edge_to_logical(
    local: u32,
    logical_size: u32,
    physical_size: u32,
    round_up: bool,
) -> u32 {
    let numerator = u128::from(local) * u128::from(logical_size);
    let denominator = u128::from(physical_size);
    let value = if round_up {
        div_round_up(numerator, denominator)
    } else {
        numerator / denominator
    };
    u32::try_from(value).expect("logical texture coverage fits its domain dimension")
}

fn physical_coverage_to_logical_rect(
    coverage: GraphTexturePhysicalRect,
    texture: &GraphTexturePlan,
) -> Option<EffectRect> {
    if coverage.width() == 0
        || coverage.height() == 0
        || texture.width == 0
        || texture.height == 0
        || texture.domain.width == 0
        || texture.domain.height == 0
    {
        return None;
    }
    let left = physical_edge_to_logical(
        coverage.left.min(texture.width),
        texture.domain.width,
        texture.width,
        false,
    );
    let top = physical_edge_to_logical(
        coverage.top.min(texture.height),
        texture.domain.height,
        texture.height,
        false,
    );
    let right = physical_edge_to_logical(
        coverage.right.min(texture.width),
        texture.domain.width,
        texture.width,
        true,
    );
    let bottom = physical_edge_to_logical(
        coverage.bottom.min(texture.height),
        texture.domain.height,
        texture.height,
        true,
    );
    let x = i64::from(texture.domain.x) + i64::from(left);
    let y = i64::from(texture.domain.y) + i64::from(top);
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    EffectRect::new(
        i32::try_from(x).ok()?,
        i32::try_from(y).ok()?,
        width,
        height,
    )
}

#[derive(Clone, Copy)]
struct TextureAxisMapping {
    output_size: u32,
    output_domain_origin: i32,
    output_domain_size: u32,
    input_size: u32,
    input_domain_origin: i32,
    input_domain_size: u32,
}

fn output_center_to_input_texel(
    output_center: f64,
    mapping: TextureAxisMapping,
    logical_mapping: bool,
) -> f64 {
    if logical_mapping {
        let logical_position = f64::from(mapping.output_domain_origin)
            + output_center * f64::from(mapping.output_domain_size)
                / f64::from(mapping.output_size);
        (logical_position - f64::from(mapping.input_domain_origin)) * f64::from(mapping.input_size)
            / f64::from(mapping.input_domain_size)
            - 0.5
    } else {
        output_center * f64::from(mapping.input_size) / f64::from(mapping.output_size) - 0.5
    }
}

fn sampled_input_axis_bounds(
    output_start: u32,
    output_end: u32,
    mapping: TextureAxisMapping,
    radius: f64,
    logical_mapping: bool,
    linear_filter_support: bool,
) -> Option<(u32, u32)> {
    if output_start >= output_end || mapping.output_size == 0 || mapping.input_size == 0 {
        return None;
    }
    let first_sample =
        output_center_to_input_texel(f64::from(output_start) + 0.5, mapping, logical_mapping)
            - radius;
    let last_sample = output_center_to_input_texel(
        f64::from(output_end.saturating_sub(1)) + 0.5,
        mapping,
        logical_mapping,
    ) + radius;
    if !first_sample.is_finite() || !last_sample.is_finite() {
        return None;
    }
    if last_sample < 0.0 {
        return Some((0, 1));
    }
    if first_sample >= f64::from(mapping.input_size) {
        return Some((mapping.input_size - 1, mapping.input_size));
    }
    let left = first_sample
        .floor()
        .clamp(0.0, f64::from(mapping.input_size)) as u32;
    let right_unclipped = if linear_filter_support {
        last_sample.floor() + 2.0
    } else {
        last_sample.ceil() + 1.0
    };
    let right = right_unclipped.clamp(0.0, f64::from(mapping.input_size)) as u32;
    (right > left).then_some((left, right))
}

fn map_region_to_input_texture(
    demanded_output: &EffectRegion,
    output: &GraphTexturePlan,
    input: &GraphTexturePlan,
    radius_x: f64,
    radius_y: f64,
    logical_mapping: bool,
    linear_filter_support: bool,
) -> Option<EffectRegion> {
    if output.width == 0
        || output.height == 0
        || input.width == 0
        || input.height == 0
        || output.domain.width == 0
        || output.domain.height == 0
        || input.domain.width == 0
        || input.domain.height == 0
        || demanded_output.bounding_rect().is_none()
    {
        return None;
    }

    let mut result = EffectRegion::empty();
    let mut bounds: Option<EffectRect> = None;
    for requested in demanded_output.rects() {
        let Some(output_coverage) = logical_rect_to_physical_coverage(*requested, output) else {
            continue;
        };
        let (left, right) = sampled_input_axis_bounds(
            output_coverage.left,
            output_coverage.right,
            TextureAxisMapping {
                output_size: output.width,
                output_domain_origin: output.domain.x,
                output_domain_size: output.domain.width,
                input_size: input.width,
                input_domain_origin: input.domain.x,
                input_domain_size: input.domain.width,
            },
            radius_x,
            logical_mapping,
            linear_filter_support,
        )?;
        let (top, bottom) = sampled_input_axis_bounds(
            output_coverage.top,
            output_coverage.bottom,
            TextureAxisMapping {
                output_size: output.height,
                output_domain_origin: output.domain.y,
                output_domain_size: output.domain.height,
                input_size: input.height,
                input_domain_origin: input.domain.y,
                input_domain_size: input.domain.height,
            },
            radius_y,
            logical_mapping,
            linear_filter_support,
        )?;
        let required = GraphTexturePhysicalRect {
            left,
            top,
            right,
            bottom,
        };
        let mapped = physical_coverage_to_logical_rect(required, input)?;
        // Same overflow check as recomputing the whole bounding rect after
        // every push, without the quadratic rescan.
        bounds = Some(match bounds {
            Some(bounds) => bounds.union(mapped)?,
            None => mapped,
        });
        result.push_covering(mapped);
    }
    Some(result)
}

/// Returns the current logical input region needed to rasterize a pass output
/// region. The result is expressed in the input texture's logical domain and
/// includes the implemented shader sampling footprint and linear-filter
/// support. Executors use this same calculation when checking producer
/// validity before a pass samples an input.
pub fn required_input_region(
    pass: &CompiledRenderPass,
    demanded_output: &EffectRegion,
    output: &GraphTexturePlan,
    input: &GraphTexturePlan,
) -> Option<EffectRegion> {
    if let Some(terminal) = pass.terminal_kawase.as_ref() {
        return required_terminal_kawase_input_region(
            pass,
            demanded_output,
            output,
            input,
            terminal,
        );
    }
    let (mut radius_x, mut radius_y, logical_mapping, linear_filter_support) =
        pass_input_sampling_radius(pass)?;
    if let Some(EffectNodeKind::CustomFragment(_)) = pass.stage.as_ref() {
        radius_x *= f64::from(input.width) / f64::from(input.domain.width.max(1));
        radius_y *= f64::from(input.height) / f64::from(input.domain.height.max(1));
    }
    map_region_to_input_texture(
        demanded_output,
        output,
        input,
        radius_x,
        radius_y,
        logical_mapping,
        linear_filter_support,
    )
}

fn required_terminal_kawase_input_region(
    pass: &CompiledRenderPass,
    demanded_output: &EffectRegion,
    output: &GraphTexturePlan,
    input: &GraphTexturePlan,
    terminal: &CompiledTerminalKawaseComposite,
) -> Option<EffectRegion> {
    if pass.kind != RenderPassKind::Composite
        || pass.inputs.as_slice() != [input.id]
        || pass.output != Some(output.id)
        || output.source != GraphTextureSource::Output
        || !terminal.blur_radius.is_finite()
        || terminal.blur_radius.is_sign_negative()
        || terminal.virtual_full_resolution.width == 0
        || terminal.virtual_full_resolution.height == 0
        || terminal.virtual_full_resolution.width != terminal.virtual_full_resolution.domain.width
        || terminal.virtual_full_resolution.height != terminal.virtual_full_resolution.domain.height
        || terminal.virtual_full_resolution.domain != input.domain
        || input.width != ceil_div(terminal.virtual_full_resolution.width, 2)
        || input.height != ceil_div(terminal.virtual_full_resolution.height, 2)
        || terminal.virtual_full_resolution.working_space != EffectWorkingSpace::LinearSrgb
        || terminal.virtual_full_resolution.working_space != input.working_space
        || terminal.virtual_full_resolution.origin != input.origin
    {
        return None;
    }

    // Recreate the three removed logical mappings exactly: the old Composite
    // sampled the Fragment output, the Fragment sampled the final Upsample
    // output, and that Upsample sampled the retained half-resolution texture.
    let virtual_layout = terminal.virtual_full_resolution;
    let virtual_upsample_output = GraphTexturePlan {
        id: input.id,
        source: GraphTextureSource::Intermediate,
        width: virtual_layout.width,
        height: virtual_layout.height,
        domain: virtual_layout.domain,
        working_space: virtual_layout.working_space,
        origin: virtual_layout.origin,
        first_use: None,
        last_use: None,
    };
    let virtual_fragment_output = virtual_upsample_output.clone();
    let composite_input = map_region_to_input_texture(
        demanded_output,
        output,
        &virtual_fragment_output,
        0.0,
        0.0,
        true,
        true,
    )?;
    let fragment_input = map_region_to_input_texture(
        &composite_input,
        &virtual_fragment_output,
        &virtual_upsample_output,
        0.0,
        0.0,
        false,
        false,
    )?;
    let radius = f64::from(terminal.blur_radius);
    map_region_to_input_texture(
        &fragment_input,
        &virtual_upsample_output,
        input,
        radius,
        radius,
        false,
        true,
    )
}

#[cfg(test)]
#[derive(Debug)]
struct EffectDependencyCoverage {
    consumer_pass: GraphPassId,
    producer_pass: GraphPassId,
    required_input: EffectRegion,
    produced_output: EffectRegion,
}

#[cfg(test)]
fn debug_effect_dependency_coverage(
    graph: &CompiledFrameGraph,
    demand: &EffectExecutionDemand,
) -> Vec<EffectDependencyCoverage> {
    let producers = texture_producers(graph);
    let mut coverage = Vec::new();
    for pass in &graph.passes {
        let Some(demanded_output) = demand.pass_output_region(pass.id) else {
            continue;
        };
        if demanded_output.is_empty() {
            continue;
        }
        let Some(output_id) = pass.output else {
            continue;
        };
        let Some(output) = graph
            .textures
            .iter()
            .find(|texture| texture.id == output_id)
        else {
            continue;
        };
        for input_id in &pass.inputs {
            let Some(input_index) = graph
                .textures
                .iter()
                .position(|texture| texture.id == *input_id)
            else {
                continue;
            };
            let input = &graph.textures[input_index];
            if matches!(
                input.source,
                GraphTextureSource::PrecomputedBackdrop | GraphTextureSource::Static(_)
            ) {
                continue;
            }
            let Some(producer) = producers.get(input_index).copied() else {
                continue;
            };
            let Some(producer_pass_index) = producer.pass_index else {
                continue;
            };
            let Some(required_input) = required_input_region(pass, demanded_output, output, input)
            else {
                continue;
            };
            let producer_pass = &graph.passes[producer_pass_index];
            let produced_output = demand
                .pass_output_region(producer_pass.id)
                .cloned()
                .unwrap_or_else(EffectRegion::empty);
            coverage.push(EffectDependencyCoverage {
                consumer_pass: pass.id,
                producer_pass: producer_pass.id,
                required_input,
                produced_output,
            });
        }
    }
    coverage
}

fn full_region_is_demanded(region: &EffectRegion, domain: EffectRect) -> bool {
    region.bounding_rect().is_none() || (region.rects().len() == 1 && region.rects()[0] == domain)
}

fn update_pass_plan_stats(
    graph: &CompiledFrameGraph,
    pass_regions: &[EffectPassExecutionDemand],
    conservative_instances: &[EffectInstanceId],
    stats: &mut EffectDemandPlanStats,
) {
    stats.pass_count_selected = 0;
    stats.partial_pass_count = 0;
    stats.full_domain_pass_count = 0;
    stats.max_pass_region_rect_count = 0;
    stats.pass_conservative_fallbacks = 0;
    for pass_demand in pass_regions {
        if pass_demand.output_region.is_empty() {
            continue;
        }
        stats.pass_count_selected = stats.pass_count_selected.saturating_add(1);
        stats.max_pass_region_rect_count = stats
            .max_pass_region_rect_count
            .max(pass_demand.output_region.rects().len());
        let full_domain = graph
            .passes
            .iter()
            .find(|pass| pass.id == pass_demand.id)
            .and_then(|pass| pass.output)
            .and_then(|output| graph.textures.iter().find(|texture| texture.id == output))
            .is_some_and(|texture| {
                full_region_is_demanded(&pass_demand.output_region, texture.domain)
            });
        if full_domain {
            stats.full_domain_pass_count = stats.full_domain_pass_count.saturating_add(1);
        } else {
            stats.partial_pass_count = stats.partial_pass_count.saturating_add(1);
        }
        if graph
            .passes
            .iter()
            .find(|pass| pass.id == pass_demand.id)
            .is_some_and(|pass| conservative_instances.contains(&pass.instance))
        {
            stats.pass_conservative_fallbacks = stats.pass_conservative_fallbacks.saturating_add(1);
        }
    }
}

fn plan_effect_pass_execution_demand(
    graph: &CompiledFrameGraph,
    demand: &mut EffectExecutionDemand,
    full_kawase: bool,
) {
    if demand.is_conservative_full() {
        demand.passes = conservative_pass_demands(graph, &demand.instances);
        update_pass_plan_stats(
            graph,
            &demand.passes,
            &demand.conservative_instances,
            &mut demand.plan_stats,
        );
        return;
    }

    let producers = texture_producers(graph);
    let mut pass_regions = vec![EffectRegion::empty(); graph.passes.len()];
    let mut conservative_instances = Vec::new();
    for instance_demand in &demand.instances {
        let final_pass = graph.passes.iter().enumerate().rev().find(|(_, pass)| {
            pass.instance == instance_demand.id
                && matches!(
                    pass.kind,
                    RenderPassKind::Composite | RenderPassKind::OutputPostProcess
                )
        });
        let Some((pass_index, pass)) = final_pass else {
            mark_instance_conservative(demand, &mut conservative_instances, instance_demand.id);
            continue;
        };
        let Some(output) = pass.output.and_then(|id| graph_texture_index(graph, id)) else {
            mark_instance_conservative(demand, &mut conservative_instances, instance_demand.id);
            continue;
        };
        let output_plan = &graph.textures[output];
        let Some(instance) = graph
            .instances
            .iter()
            .find(|instance| instance.id == instance_demand.id)
        else {
            mark_instance_conservative(demand, &mut conservative_instances, instance_demand.id);
            continue;
        };
        let seed_candidate = pass.damage.union(&instance_demand.output_region);
        let seed_result =
            seed_candidate.intersect_bounded_within_result(&instance.output_influence_region);
        if seed_result.overflowed {
            demand.plan_stats.region_representation_overflows = demand
                .plan_stats
                .region_representation_overflows
                .saturating_add(1);
            demand.plan_stats.visible_clip_fallbacks =
                demand.plan_stats.visible_clip_fallbacks.saturating_add(1);
        }
        let seed = seed_result.region.intersect_rect(output_plan.domain);
        if seed.bounding_rect().is_none() {
            mark_instance_conservative(demand, &mut conservative_instances, instance_demand.id);
        } else {
            pass_regions[pass_index] = seed;
        }
    }

    let selected_passes = graph
        .passes
        .iter()
        .map(|pass| instance_is_selected(demand, pass.instance))
        .collect::<Vec<_>>();
    if full_kawase {
        for (pass_index, pass) in graph.passes.iter().enumerate() {
            if selected_passes[pass_index]
                && matches!(
                    pass.kind,
                    RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
                )
            {
                pass_regions[pass_index] = full_pass_region(graph, pass);
            }
        }
    }
    let mut pass_dependency_propagations = 0usize;
    let mut visited_edges = Vec::new();
    for pass_index in (0..graph.passes.len()).rev() {
        if !selected_passes[pass_index] || pass_regions[pass_index].is_empty() {
            continue;
        }
        let pass = &graph.passes[pass_index];
        let Some(output_id) = pass.output else {
            mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
            continue;
        };
        let Some(output_index) = graph_texture_index(graph, output_id) else {
            mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
            continue;
        };
        let output_plan = &graph.textures[output_index];
        if matches!(
            pass.kind,
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
        ) {
            continue;
        }
        for input_id in &pass.inputs {
            let Some(input_index) = graph_texture_index(graph, *input_id) else {
                mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
                continue;
            };
            let input_plan = &graph.textures[input_index];
            if matches!(
                input_plan.source,
                GraphTextureSource::PrecomputedBackdrop | GraphTextureSource::Static(_)
            ) {
                continue;
            }
            let Some(producer) = producers.get(input_index).copied() else {
                mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
                continue;
            };
            if !producer.valid {
                mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
                continue;
            }
            let Some(producer_index) = producer.pass_index else {
                mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
                continue;
            };
            if graph.passes[producer_index].instance != pass.instance {
                mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
                mark_instance_conservative(
                    demand,
                    &mut conservative_instances,
                    graph.passes[producer_index].instance,
                );
                continue;
            }
            if producer_index >= pass_index {
                mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
                mark_instance_conservative(
                    demand,
                    &mut conservative_instances,
                    graph.passes[producer_index].instance,
                );
                continue;
            }
            if visited_edges.contains(&(pass_index, producer_index)) {
                continue;
            }
            visited_edges.push((pass_index, producer_index));
            let Some(required) =
                required_input_region(pass, &pass_regions[pass_index], output_plan, input_plan)
            else {
                mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
                continue;
            };
            if required.is_empty() {
                continue;
            }
            pass_dependency_propagations = pass_dependency_propagations.saturating_add(1);
            let (next, coalesced) = pass_regions[producer_index].union_with_diagnostics(&required);
            if coalesced {
                demand.plan_stats.work_region_bbox_coalesces = demand
                    .plan_stats
                    .work_region_bbox_coalesces
                    .saturating_add(1);
            }
            if next.bounding_rect().is_none() {
                mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
                mark_instance_conservative(
                    demand,
                    &mut conservative_instances,
                    graph.passes[producer_index].instance,
                );
            } else {
                pass_regions[producer_index] = next;
            }
        }
    }

    for (pass_index, pass) in graph.passes.iter().enumerate() {
        if conservative_instances.contains(&pass.instance) {
            pass_regions[pass_index] =
                conservative_pass_region(graph, pass, demand.output_region(pass.instance));
        }
        if full_kawase
            && selected_passes[pass_index]
            && matches!(
                pass.kind,
                RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
            )
        {
            pass_regions[pass_index] = full_pass_region(graph, pass);
        }
    }
    demand.conservative_instances = conservative_instances;
    demand.passes = graph
        .passes
        .iter()
        .enumerate()
        .filter(|(_, pass)| instance_is_selected(demand, pass.instance))
        .map(|(pass_index, pass)| EffectPassExecutionDemand {
            id: pass.id,
            output_region: pass_regions[pass_index].clone(),
        })
        .collect();
    demand.plan_stats.pass_dependency_propagations = pass_dependency_propagations;
    update_pass_plan_stats(
        graph,
        &demand.passes,
        &demand.conservative_instances,
        &mut demand.plan_stats,
    );
}

pub(crate) fn graph_execution_metadata_issue(
    graph: &CompiledFrameGraph,
) -> Option<GraphExecutionMetadataIssue> {
    // The compiler records dependencies from checkpoints that precede the
    // current instance. Demand planning relies on that topological ordering,
    // so malformed metadata takes the conservative fallback below.
    for (index, instance) in graph.instances.iter().enumerate() {
        if unique_instance_index(graph, instance.id) != Some(index) {
            return Some(GraphExecutionMetadataIssue {
                kind: GraphExecutionMetadataIssueKind::InstanceIdNotUnique,
                instance_id: Some(instance.id),
                dependency_id: None,
                pass_id: None,
                texture_id: None,
            });
        }
        for dependency_id in &instance.dependencies {
            let Some(dependency_index) = unique_instance_index(graph, *dependency_id) else {
                return Some(GraphExecutionMetadataIssue {
                    kind: GraphExecutionMetadataIssueKind::DependencyMissingOrNotUnique,
                    instance_id: Some(instance.id),
                    dependency_id: Some(*dependency_id),
                    pass_id: None,
                    texture_id: None,
                });
            };
            if dependency_index >= index {
                return Some(GraphExecutionMetadataIssue {
                    kind: GraphExecutionMetadataIssueKind::DependencyNotEarlier,
                    instance_id: Some(instance.id),
                    dependency_id: Some(*dependency_id),
                    pass_id: None,
                    texture_id: None,
                });
            }
        }
    }
    for pass in &graph.passes {
        if unique_instance_index(graph, pass.instance).is_none() {
            return Some(GraphExecutionMetadataIssue {
                kind: GraphExecutionMetadataIssueKind::PassInstanceMissingOrNotUnique,
                instance_id: Some(pass.instance),
                dependency_id: None,
                pass_id: Some(pass.id),
                texture_id: None,
            });
        }
        for texture_id in pass.inputs.iter().chain(pass.output.iter()) {
            if !graph
                .textures
                .iter()
                .any(|texture| texture.id == *texture_id)
            {
                return Some(GraphExecutionMetadataIssue {
                    kind: GraphExecutionMetadataIssueKind::PassTextureMissing,
                    instance_id: None,
                    dependency_id: None,
                    pass_id: Some(pass.id),
                    texture_id: Some(*texture_id),
                });
            }
        }
    }
    None
}

#[cfg(test)]
fn graph_execution_metadata_is_complete(graph: &CompiledFrameGraph) -> bool {
    graph_execution_metadata_issue(graph).is_none()
}

impl CompiledFrameGraph {
    /// Returns a bounded, deterministic description suitable for diagnostics.
    /// It names logical stages and allocation geometry but never includes shader
    /// source or user-provided uniform values.
    pub fn explain(&self) -> String {
        let capture_pixels = self
            .textures
            .iter()
            .filter(|texture| {
                matches!(
                    texture.source,
                    GraphTextureSource::CapturedScene | GraphTextureSource::CapturedTarget
                )
            })
            .map(|texture| u64::from(texture.width).saturating_mul(u64::from(texture.height)))
            .sum::<u64>();
        let output_pixels = region_pixels(&self.final_damage);
        let mut explanation = format!(
            "effects graph: instances={} passes={} textures={} peak_live={} capture_px={} output_px={}\n",
            self.stats.effect_instances,
            self.stats.passes,
            self.stats.textures,
            self.stats.peak_live_intermediates,
            capture_pixels,
            output_pixels,
        );
        for (index, pass) in self.passes.iter().enumerate() {
            let _ = write!(
                explanation,
                "  #{index} {} instance={} anchor={} ",
                pass_label(pass),
                pass.instance.get(),
                anchor_label(pass.anchor),
            );
            if let Some(input) = pass.inputs.first() {
                let _ = write!(explanation, "input=t{} ", input.get());
            }
            if pass.inputs.len() > 1 {
                let _ = write!(explanation, "inputs={} ", pass.inputs.len());
            }
            if let Some(output) = pass.output {
                let _ = write!(explanation, "output=t{} ", output.get());
                if let Some(texture) = self.textures.iter().find(|texture| texture.id == output) {
                    let _ = write!(explanation, "size={}x{} ", texture.width, texture.height);
                }
            }
            if let Some(radius) = pass.blur_radius {
                let _ = write!(explanation, "radius={radius} ");
            }
            explanation.push('\n');
        }
        explanation
    }
}

fn pass_label(pass: &CompiledRenderPass) -> &'static str {
    match pass.kind {
        RenderPassKind::SceneCapture => "capture_scene",
        RenderPassKind::SurfaceCapture => "capture_target",
        RenderPassKind::NormalizeInput => "normalize_input",
        RenderPassKind::DualKawaseDownsample => "kawase_down",
        RenderPassKind::DualKawaseUpsample => "kawase_up",
        RenderPassKind::Fragment => pass.stage.as_ref().map_or("fragment", node_label),
        RenderPassKind::Blend => "blend",
        RenderPassKind::Mask => "mask",
        RenderPassKind::Composite => "composite",
        RenderPassKind::OutputPostProcess => "output_post_process",
    }
}

fn node_label(node: &EffectNodeKind) -> &'static str {
    match node {
        EffectNodeKind::Source(_) => "source",
        EffectNodeKind::DualKawaseBlur(_) => "kawase",
        EffectNodeKind::ColorMatrix(_) => "color_matrix",
        EffectNodeKind::Tint(_) => "tint",
        EffectNodeKind::Noise(_) => "noise",
        EffectNodeKind::CustomFragment(_) => "custom",
        EffectNodeKind::Blend(_) => "blend",
        EffectNodeKind::Mask(_) => "mask",
    }
}

fn anchor_label(anchor: EffectAnchor) -> String {
    match anchor {
        EffectAnchor::BeforeSurface(id) => format!("before_surface={id}"),
        EffectAnchor::ReplaceSurface(id) => format!("replace_surface={id}"),
        EffectAnchor::AfterSurface(id) => format!("after_surface={id}"),
        EffectAnchor::OutputPostProcess => "output_post_process".to_owned(),
    }
}

fn region_pixels(region: &EffectRegion) -> u64 {
    region.rects().iter().fold(0u64, |total, rect| {
        total.saturating_add(u64::from(rect.width).saturating_mul(u64::from(rect.height)))
    })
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

struct GraphBuilder {
    passes: Vec<CompiledRenderPass>,
    textures: Vec<GraphTexturePlan>,
}

impl GraphBuilder {
    fn new(output_bounds: EffectRect) -> Result<(Self, GraphTextureId), RenderGraphCompileError> {
        let mut builder = Self {
            passes: Vec::new(),
            textures: Vec::new(),
        };
        let output = builder.add_texture_with_layout(
            GraphTextureSource::Output,
            output_bounds,
            output_bounds.width,
            output_bounds.height,
            EffectWorkingSpace::OutputEncodedSrgb,
        )?;
        Ok((builder, output))
    }

    fn add_texture_with_layout(
        &mut self,
        source: GraphTextureSource,
        domain: EffectRect,
        width: u32,
        height: u32,
        working_space: EffectWorkingSpace,
    ) -> Result<GraphTextureId, RenderGraphCompileError> {
        if self.textures.len() >= MAX_GRAPH_TEXTURES {
            return Err(RenderGraphCompileError::TooManyTextures);
        }
        let index = u16::try_from(self.textures.len() + 1)
            .map_err(|_| RenderGraphCompileError::TextureIdOverflow)?;
        let id = GraphTextureId::new(index).ok_or(RenderGraphCompileError::TextureIdOverflow)?;
        self.textures.push(GraphTexturePlan {
            id,
            source,
            width: width.max(1),
            height: height.max(1),
            domain,
            working_space,
            origin: GraphTextureOrigin::BottomLeft,
            first_use: None,
            last_use: None,
        });
        Ok(id)
    }

    fn touch(&mut self, texture: GraphTextureId, pass: GraphPassId) {
        let entry = self
            .textures
            .get_mut(usize::from(texture.get() - 1))
            .expect("graph texture id must refer to a builder texture");
        if entry.first_use.is_none() {
            entry.first_use = Some(pass);
        }
        entry.last_use = Some(pass);
    }

    fn texture(&self, texture: GraphTextureId) -> GraphTexturePlan {
        self.textures
            .get(usize::from(texture.get() - 1))
            .expect("graph texture id must refer to a builder texture")
            .clone()
    }

    #[allow(clippy::too_many_arguments)]
    #[expect(
        clippy::too_many_arguments,
        reason = "graph pass fields stay explicit at the lowering boundary"
    )]
    fn add_pass(
        &mut self,
        kind: RenderPassKind,
        inputs: Vec<GraphTextureId>,
        output: Option<GraphTextureId>,
        damage: EffectRegion,
        instance: EffectInstanceId,
        anchor: EffectAnchor,
        blur_radius: Option<f32>,
        anchor_scope: EffectAnchorScope,
    ) -> Result<GraphPassId, RenderGraphCompileError> {
        if self.passes.len() >= MAX_GRAPH_PASSES {
            return Err(RenderGraphCompileError::TooManyPasses);
        }
        let index = u16::try_from(self.passes.len() + 1)
            .map_err(|_| RenderGraphCompileError::TextureIdOverflow)?;
        let id = GraphPassId::new(index).ok_or(RenderGraphCompileError::TextureIdOverflow)?;
        for texture in inputs.iter().copied().chain(output) {
            self.touch(texture, id);
        }
        self.passes.push(CompiledRenderPass {
            composite_opacity: None,
            id,
            kind,
            final_kawase_upsample: false,
            inputs,
            output,
            damage,
            instance,
            anchor,
            blur_radius,
            stage: None,
            fused_stages: Vec::new(),
            parameter_block: super::EffectParameterBlock::default(),
            coverage: None,
            alpha_mode: EffectAlphaMode::Preserve,
            encode_output: false,
            color_conversion: EffectColorConversion::None,
            checkpoint_dependencies: Vec::new(),
            visual_group: None,
            anchor_scope,
            visible_clip_fallback: None,
            terminal_kawase: None,
        });
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn add_stage_pass(
        &mut self,
        kind: RenderPassKind,
        inputs: Vec<GraphTextureId>,
        output: Option<GraphTextureId>,
        damage: EffectRegion,
        instance: EffectInstanceId,
        anchor: EffectAnchor,
        stage: EffectNodeKind,
        anchor_scope: EffectAnchorScope,
    ) -> Result<GraphPassId, RenderGraphCompileError> {
        let pass = self.add_pass(
            kind,
            inputs,
            output,
            damage,
            instance,
            anchor,
            None,
            anchor_scope,
        )?;
        self.passes
            .last_mut()
            .expect("stage pass was appended")
            .stage = Some(stage);
        self.passes
            .last_mut()
            .expect("stage pass was appended")
            .parameter_block = super::EffectParameterBlock::default();
        Ok(pass)
    }
}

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
    let variants =
        SharedFrameExecutionVariants::from(compile_frame_execution_variants_with_options_uncached(
            scene,
            source_damage,
            output_bounds,
            registry,
            options,
        )?);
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
        eprintln!("typhon.compile_memo hits={hits} misses={misses} {reasons}");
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

fn build_pass_position_map(passes: &[CompiledRenderPass]) -> Vec<Option<usize>> {
    let max_pass_id = passes
        .iter()
        .map(|pass| usize::from(pass.id.get()))
        .max()
        .unwrap_or(0);
    let mut position_by_id = vec![None; max_pass_id.saturating_add(1)];
    for (position, pass) in passes.iter().enumerate() {
        let id = usize::from(pass.id.get());
        debug_assert!(
            id <= MAX_GRAPH_PASSES,
            "compiled pass ID must fit the graph pass bound"
        );
        #[cfg(test)]
        note_peak_live_pass_position_map_entry();
        if let Some(mapped_position) = position_by_id.get_mut(id) {
            debug_assert!(
                mapped_position.is_none(),
                "compiled pass IDs must be unique for peak-live mapping"
            );
            *mapped_position = Some(position);
        }
    }
    position_by_id
}

fn peak_live_intermediates(passes: &[CompiledRenderPass], textures: &[GraphTexturePlan]) -> usize {
    if passes.is_empty() {
        return 0;
    }

    let position_by_id = build_pass_position_map(passes);

    let mut delta = vec![0_i32; passes.len() + 1];
    for texture in textures
        .iter()
        .filter(|texture| texture.source == GraphTextureSource::Intermediate)
    {
        let (first, last) = match (texture.first_use, texture.last_use) {
            (None, None) => continue,
            (None, Some(_)) | (Some(_), None) => {
                debug_assert!(false, "intermediate texture must have a complete lifetime");
                continue;
            }
            (Some(first), Some(last)) => (first, last),
        };
        let interval = match (
            position_by_id
                .get(usize::from(first.get()))
                .copied()
                .flatten(),
            position_by_id
                .get(usize::from(last.get()))
                .copied()
                .flatten(),
        ) {
            (Some(first), Some(last)) if first <= last => (first, last),
            (Some(first), Some(last)) => {
                debug_assert!(first <= last);
                continue;
            }
            _ => {
                debug_assert!(
                    false,
                    "intermediate texture lifetime references a removed pass"
                );
                (0, passes.len() - 1)
            }
        };
        #[cfg(test)]
        note_peak_live_interval_insertion();
        delta[interval.0] += 1;
        delta[interval.1 + 1] -= 1;
    }

    let mut live = 0_i32;
    let mut peak = 0_i32;
    for change in delta.into_iter().take(passes.len()) {
        #[cfg(test)]
        note_peak_live_sweep_step();
        live += change;
        peak = peak.max(live);
    }
    usize::try_from(peak).unwrap_or(0)
}

fn fuse_compatible_local_stages(builder: &mut GraphBuilder) {
    let mut index = 0;
    while index + 1 < builder.passes.len() {
        let (first, second) = (&builder.passes[index], &builder.passes[index + 1]);
        let Some(first_stage) = first.stage.as_ref() else {
            index += 1;
            continue;
        };
        let Some(first_output) = first.output else {
            index += 1;
            continue;
        };
        let Some(second_stage) = builder.passes[index + 1].stage.as_ref() else {
            index += 1;
            continue;
        };
        let can_fuse = first.kind == RenderPassKind::Fragment
            && second.kind == RenderPassKind::Fragment
            && first.instance == second.instance
            && second.inputs.len() == 1
            && second.inputs[0] == first_output
            && first.fused_stages.is_empty()
            && second.fused_stages.is_empty()
            && compatible_local_stage_order(first_stage, second_stage)
            && builder
                .textures
                .iter()
                .find(|texture| texture.id == first_output)
                .is_some_and(|texture| texture.last_use == Some(second.id));
        if !can_fuse {
            index += 1;
            continue;
        }
        let second_stage = second_stage.clone();
        let old_output = first.output.expect("fusion input output exists");
        let new_output = second.output.expect("fusion output exists");
        let second_id = second.id;
        let first_id = first.id;
        builder.passes[index].output = Some(new_output);
        builder.passes[index].damage = builder.passes[index + 1].damage.clone();
        builder.passes[index].fused_stages.push(second_stage);
        builder.passes.remove(index + 1);
        if let Some(texture) = builder
            .textures
            .iter_mut()
            .find(|texture| texture.id == old_output)
        {
            texture.first_use = None;
            texture.last_use = None;
        }
        if let Some(texture) = builder
            .textures
            .iter_mut()
            .find(|texture| texture.id == new_output)
        {
            if texture.first_use == Some(second_id) {
                texture.first_use = Some(first_id);
            }
            if texture.last_use == Some(second_id) {
                texture.last_use = Some(first_id);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct TerminalKawaseFusionStats {
    candidates: usize,
    fusions: usize,
    passes_elided: usize,
}

struct TerminalKawaseTailRewrite {
    retained_input: GraphTextureId,
    composite_index: usize,
    metadata: CompiledTerminalKawaseComposite,
    parameter_block: super::EffectParameterBlock,
}

fn fuse_terminal_kawase_composites(
    builder: &mut GraphBuilder,
    enabled: bool,
) -> TerminalKawaseFusionStats {
    let mut stats = TerminalKawaseFusionStats::default();
    let mut index = 0;
    while index + 2 < builder.passes.len() {
        let is_terminal_shape = builder.passes[index].kind == RenderPassKind::DualKawaseUpsample
            && builder.passes[index + 1].kind == RenderPassKind::Fragment
            && builder.passes[index + 2].kind == RenderPassKind::Composite;
        if !is_terminal_shape {
            index += 1;
            continue;
        }

        stats.candidates = stats.candidates.saturating_add(1);
        let rewrite = enabled
            .then(|| terminal_kawase_tail_rewrite(builder, index, index + 1, index + 2))
            .flatten();
        let Some(rewrite) = rewrite else {
            index += 1;
            continue;
        };

        let TerminalKawaseTailRewrite {
            retained_input,
            composite_index,
            metadata,
            parameter_block,
        } = rewrite;
        let composite = &mut builder.passes[composite_index];
        composite.inputs[0] = retained_input;
        composite.terminal_kawase = Some(metadata);
        composite.parameter_block = parameter_block;
        builder.passes.remove(index + 1);
        builder.passes.remove(index);
        stats.fusions = stats.fusions.saturating_add(1);
        stats.passes_elided = stats.passes_elided.saturating_add(2);
        index += 1;
    }
    stats
}

fn terminal_kawase_tail_rewrite(
    builder: &GraphBuilder,
    upsample_index: usize,
    fragment_index: usize,
    composite_index: usize,
) -> Option<TerminalKawaseTailRewrite> {
    let upsample = builder.passes.get(upsample_index)?;
    let fragment = builder.passes.get(fragment_index)?;
    let composite = builder.passes.get(composite_index)?;
    if upsample.kind != RenderPassKind::DualKawaseUpsample
        || fragment.kind != RenderPassKind::Fragment
        || composite.kind != RenderPassKind::Composite
        || upsample.instance != fragment.instance
        || fragment.instance != composite.instance
        || upsample.anchor != fragment.anchor
        || fragment.anchor != composite.anchor
        || upsample.anchor_scope != fragment.anchor_scope
        || fragment.anchor_scope != composite.anchor_scope
        || upsample.inputs.len() != 1
        || fragment.inputs.len() != 1
        || composite.inputs.len() != 1
        || upsample.stage.is_some()
        || fragment.stage.is_none()
        || composite.stage.is_some()
        || !upsample.fused_stages.is_empty()
        || composite.terminal_kawase.is_some()
        || !pass_has_transferable_intermediate_metadata(upsample)
        || !pass_has_transferable_intermediate_metadata(fragment)
        || fragment.visual_group != composite.visual_group
    {
        return None;
    }

    let upsample_output = upsample.output?;
    let fragment_output = fragment.output?;
    let retained_input = upsample.inputs[0];
    if fragment.inputs[0] != upsample_output || composite.inputs[0] != fragment_output {
        return None;
    }
    let radius = upsample.blur_radius?;
    if !radius.is_finite() || radius.is_sign_negative() {
        return None;
    }

    let upsample_texture = builder
        .textures
        .iter()
        .find(|texture| texture.id == upsample_output)?;
    let fragment_texture = builder
        .textures
        .iter()
        .find(|texture| texture.id == fragment_output)?;
    let retained_texture = builder
        .textures
        .iter()
        .find(|texture| texture.id == retained_input)?;
    let composite_output = composite
        .output
        .and_then(|output| builder.textures.iter().find(|texture| texture.id == output))?;
    if retained_texture.source != GraphTextureSource::Intermediate
        || upsample_texture.source != GraphTextureSource::Intermediate
        || fragment_texture.source != GraphTextureSource::Intermediate
        || composite_output.source != GraphTextureSource::Output
        || retained_texture.domain != upsample_texture.domain
        || upsample_texture.domain != fragment_texture.domain
        || retained_texture.working_space != EffectWorkingSpace::LinearSrgb
        || upsample_texture.working_space != EffectWorkingSpace::LinearSrgb
        || fragment_texture.working_space != EffectWorkingSpace::LinearSrgb
        || upsample.color_conversion != EffectColorConversion::None
        || fragment.color_conversion != EffectColorConversion::None
        || composite.color_conversion != EffectColorConversion::EncodeLinearToSrgb
        || !composite.encode_output
        || fragment_texture.width != fragment_texture.domain.width
        || fragment_texture.height != fragment_texture.domain.height
        || upsample_texture.width != fragment_texture.width
        || upsample_texture.height != fragment_texture.height
        || retained_texture.width != ceil_div(fragment_texture.width, 2)
        || retained_texture.height != ceil_div(fragment_texture.height, 2)
        || retained_texture.origin != upsample_texture.origin
        || upsample_texture.origin != fragment_texture.origin
        || count_texture_consumers(&builder.passes, upsample_output) != 1
        || count_texture_consumers(&builder.passes, fragment_output) != 1
    {
        return None;
    }

    let local_stage = fragment.stage.as_ref()?.clone();
    if !valid_terminal_local_stage_chain(&local_stage, &fragment.fused_stages) {
        return None;
    }
    Some(TerminalKawaseTailRewrite {
        retained_input,
        composite_index,
        metadata: CompiledTerminalKawaseComposite {
            blur_radius: radius,
            local_stage,
            fused_local_stages: fragment.fused_stages.clone(),
            virtual_full_resolution: CompiledTerminalTextureLayout {
                width: fragment_texture.width,
                height: fragment_texture.height,
                domain: fragment_texture.domain,
                working_space: fragment_texture.working_space,
                origin: fragment_texture.origin,
            },
        },
        parameter_block: fragment.parameter_block.clone(),
    })
}

fn pass_has_transferable_intermediate_metadata(pass: &CompiledRenderPass) -> bool {
    pass.coverage.is_none()
        && pass.alpha_mode == EffectAlphaMode::Preserve
        && !pass.encode_output
        && pass.color_conversion == EffectColorConversion::None
        && pass.checkpoint_dependencies.is_empty()
        && pass.visible_clip_fallback.is_none()
        && pass.terminal_kawase.is_none()
}

fn valid_terminal_local_stage_chain(first: &EffectNodeKind, fused: &[EffectNodeKind]) -> bool {
    fn rank(stage: &EffectNodeKind) -> Option<u8> {
        Some(match stage {
            EffectNodeKind::ColorMatrix(_) => 0,
            EffectNodeKind::Tint(_) => 1,
            EffectNodeKind::Noise(_) => 2,
            _ => return None,
        })
    }
    let Some(mut previous) = rank(first) else {
        return false;
    };
    for stage in fused {
        let Some(current) = rank(stage) else {
            return false;
        };
        if current <= previous {
            return false;
        }
        previous = current;
    }
    true
}

fn count_texture_consumers(passes: &[CompiledRenderPass], texture: GraphTextureId) -> usize {
    passes
        .iter()
        .filter(|pass| pass.inputs.contains(&texture))
        .count()
}

fn rebuild_texture_lifetimes(builder: &mut GraphBuilder) {
    for texture in &mut builder.textures {
        texture.first_use = None;
        texture.last_use = None;
    }
    for pass in &builder.passes {
        for texture_id in pass.inputs.iter().copied().chain(pass.output) {
            let Some(texture) = builder
                .textures
                .iter_mut()
                .find(|texture| texture.id == texture_id)
            else {
                debug_assert!(false, "compiled pass must reference a planned texture");
                continue;
            };
            if texture.first_use.is_none() {
                texture.first_use = Some(pass.id);
            }
            texture.last_use = Some(pass.id);
        }
    }
}

fn compatible_local_stage_order(first: &EffectNodeKind, second: &EffectNodeKind) -> bool {
    fn rank(stage: &EffectNodeKind) -> Option<u8> {
        Some(match stage {
            EffectNodeKind::ColorMatrix(_) => 0,
            EffectNodeKind::Tint(_) => 1,
            EffectNodeKind::Noise(_) => 2,
            _ => return None,
        })
    }
    rank(first)
        .zip(rank(second))
        .is_some_and(|(first, second)| second > first)
}

struct InstanceCompilePlan<'a> {
    capture_damage: &'a EffectRegion,
    output_damage: &'a EffectRegion,
    output_bounds: EffectRect,
    checkpoint_dependencies: &'a [GraphPassId],
    output_clip_fallback: Option<EffectRegionClipFallback>,
    precomputed_backdrop: bool,
    shared_blur: Option<DualKawaseBlurSpec>,
}

fn resolve_output(
    outputs: &[Option<GraphTextureId>; MAX_EFFECT_PROGRAM_NODES],
    slot: usize,
    node: EffectNodeId,
) -> Result<GraphTextureId, RenderGraphCompileError> {
    outputs
        .get(slot)
        .copied()
        .flatten()
        .ok_or(RenderGraphCompileError::InvalidGraph(
            EffectValidationError::MissingInputNode(node),
        ))
}

fn store_output(
    outputs: &mut [Option<GraphTextureId>; MAX_EFFECT_PROGRAM_NODES],
    slot: usize,
    texture: GraphTextureId,
) -> Result<(), RenderGraphCompileError> {
    let output = outputs
        .get_mut(slot)
        .ok_or(RenderGraphCompileError::InvalidGraph(
            EffectValidationError::MissingOutputNode,
        ))?;
    *output = Some(texture);
    Ok(())
}

fn compile_instance(
    builder: &mut GraphBuilder,
    output_texture: GraphTextureId,
    instance: &ResolvedEffectInstance,
    program: &ValidatedEffectProgram,
    plan: InstanceCompilePlan<'_>,
) -> Result<GraphPassId, RenderGraphCompileError> {
    #[cfg(test)]
    note_instance_compile();
    let InstanceCompilePlan {
        capture_damage,
        output_damage,
        output_bounds,
        checkpoint_dependencies,
        output_clip_fallback,
        precomputed_backdrop,
        shared_blur,
    } = plan;
    let visual_group = instance.visual_group;
    let mut outputs = [None; MAX_EFFECT_PROGRAM_NODES];
    let mut uses_precomputed_backdrop = false;

    for (slot, step) in program.lowering.steps.iter().enumerate() {
        #[cfg(test)]
        note_node_visit();
        let node = program.program.nodes.get(step.node_index).ok_or(
            RenderGraphCompileError::InvalidGraph(EffectValidationError::MissingOutputNode),
        )?;
        match &node.kind {
            EffectNodeKind::Source(source) => {
                if let EffectSource::StaticTexture(id) = source {
                    return Err(RenderGraphCompileError::UnsupportedStaticTexture(*id));
                }
                let texture_source = match source {
                    EffectSource::Backdrop if precomputed_backdrop => {
                        GraphTextureSource::PrecomputedBackdrop
                    }
                    EffectSource::Backdrop => GraphTextureSource::CapturedScene,
                    EffectSource::TargetContent => GraphTextureSource::CapturedTarget,
                    EffectSource::StaticTexture(id) => GraphTextureSource::Static(*id),
                };
                let (domain, width, height, working_space) = match source {
                    EffectSource::Backdrop if precomputed_backdrop => (
                        output_bounds,
                        scaled_dimension(
                            output_bounds.width,
                            shared_blur.map_or(1.0, |blur| blur.scale),
                        ),
                        scaled_dimension(
                            output_bounds.height,
                            shared_blur.map_or(1.0, |blur| blur.scale),
                        ),
                        EffectWorkingSpace::LinearSrgb,
                    ),
                    EffectSource::Backdrop => {
                        let domain = super::damage::align_domain_to_output_lattice(
                            capture_damage.bounding_rect().unwrap_or(output_bounds),
                            program.aggregate_footprint.grid_alignment,
                            output_bounds,
                        );
                        (
                            domain,
                            domain.width,
                            domain.height,
                            EffectWorkingSpace::OutputEncodedSrgb,
                        )
                    }
                    EffectSource::TargetContent => (
                        instance.target_bounds,
                        instance.target_bounds.width,
                        instance.target_bounds.height,
                        EffectWorkingSpace::OutputEncodedSrgb,
                    ),
                    EffectSource::StaticTexture(_) => unreachable!("static textures are rejected"),
                };
                let texture = builder.add_texture_with_layout(
                    texture_source,
                    domain,
                    width,
                    height,
                    working_space,
                )?;
                if !precomputed_backdrop && !matches!(source, EffectSource::StaticTexture(_)) {
                    let kind = match source {
                        EffectSource::Backdrop => RenderPassKind::SceneCapture,
                        EffectSource::TargetContent => RenderPassKind::SurfaceCapture,
                        EffectSource::StaticTexture(_) => unreachable!(),
                    };
                    builder.add_pass(
                        kind,
                        Vec::new(),
                        Some(texture),
                        capture_damage.clone(),
                        instance.id,
                        instance.anchor,
                        None,
                        instance.anchor_scope,
                    )?;
                    let capture_pass = builder
                        .passes
                        .last_mut()
                        .expect("capture pass was appended");
                    if matches!(source, EffectSource::Backdrop) {
                        capture_pass.checkpoint_dependencies = checkpoint_dependencies.to_vec();
                    }
                    capture_pass.visual_group = visual_group;
                }
                store_output(&mut outputs, slot, texture)?;
            }
            EffectNodeKind::DualKawaseBlur(spec) => {
                let input_slot = step.input_slots.first().copied().ok_or(
                    RenderGraphCompileError::InvalidGraph(EffectValidationError::MissingInputNode(
                        node.id,
                    )),
                )?;
                let input = resolve_output(&outputs, input_slot, node.id)?;
                if precomputed_backdrop {
                    uses_precomputed_backdrop = true;
                    store_output(&mut outputs, slot, input)?;
                    continue;
                }
                let input_plan = builder.texture(input);
                let processing_width = scaled_dimension(input_plan.width, spec.scale);
                let processing_height = scaled_dimension(input_plan.height, spec.scale);
                let mut current = input;
                for level in 1..=spec.passes {
                    let divisor = 1_u32 << level.min(31);
                    let width = ceil_div(processing_width, divisor);
                    let height = ceil_div(processing_height, divisor);
                    let texture = builder.add_texture_with_layout(
                        GraphTextureSource::Intermediate,
                        input_plan.domain,
                        width,
                        height,
                        EffectWorkingSpace::LinearSrgb,
                    )?;
                    builder.add_pass(
                        RenderPassKind::DualKawaseDownsample,
                        vec![current],
                        Some(texture),
                        capture_damage.clone(),
                        instance.id,
                        instance.anchor,
                        Some(spec.radius),
                        instance.anchor_scope,
                    )?;
                    current = texture;
                }
                for level in (0..spec.passes).rev() {
                    let divisor = 1_u32 << level.min(31);
                    let width = ceil_div(processing_width, divisor);
                    let height = ceil_div(processing_height, divisor);
                    let texture = builder.add_texture_with_layout(
                        GraphTextureSource::Intermediate,
                        input_plan.domain,
                        width,
                        height,
                        EffectWorkingSpace::LinearSrgb,
                    )?;
                    builder.add_pass(
                        RenderPassKind::DualKawaseUpsample,
                        vec![current],
                        Some(texture),
                        output_damage.clone(),
                        instance.id,
                        instance.anchor,
                        Some(spec.radius),
                        instance.anchor_scope,
                    )?;
                    if level == 0 {
                        builder
                            .passes
                            .last_mut()
                            .expect("final Kawase upsample pass was appended")
                            .final_kawase_upsample = true;
                    }
                    current = texture;
                }
                store_output(&mut outputs, slot, current)?;
            }
            EffectNodeKind::ColorMatrix(_)
            | EffectNodeKind::Tint(_)
            | EffectNodeKind::Noise(_)
            | EffectNodeKind::CustomFragment(_)
            | EffectNodeKind::Blend(_)
            | EffectNodeKind::Mask(_) => {
                let mut inputs = step
                    .input_slots
                    .iter()
                    .copied()
                    .map(|input_slot| resolve_output(&outputs, input_slot, node.id))
                    .collect::<Result<Vec<_>, _>>()?;
                let primary_input =
                    inputs
                        .first()
                        .copied()
                        .ok_or(RenderGraphCompileError::InvalidGraph(
                            EffectValidationError::MissingInputNode(node.id),
                        ))?;
                // Stage shaders sample their input over the output's domain, so
                // the full-output shared backdrop is first cropped to the region
                // this window repairs.
                if uses_precomputed_backdrop {
                    let crop_domain = capture_damage.bounding_rect().unwrap_or(output_bounds);
                    let input_plan = builder.texture(primary_input);
                    if input_plan.domain != crop_domain {
                        let cropped = builder.add_texture_with_layout(
                            GraphTextureSource::Intermediate,
                            crop_domain,
                            crop_domain.width,
                            crop_domain.height,
                            input_plan.working_space,
                        )?;
                        builder.add_pass(
                            RenderPassKind::NormalizeInput,
                            vec![primary_input],
                            Some(cropped),
                            output_damage.expand_clamped_xy(
                                step.stage_footprint.sample_radius_x,
                                step.stage_footprint.sample_radius_y,
                                crop_domain,
                            ),
                            instance.id,
                            instance.anchor,
                            None,
                            instance.anchor_scope,
                        )?;
                        builder
                            .passes
                            .last_mut()
                            .expect("backdrop crop pass was appended")
                            .visual_group = visual_group;
                        inputs[0] = cropped;
                    }
                }
                let primary_input = inputs[0];
                let primary_plan = builder.texture(primary_input);
                let multi_input = inputs.len() > 1;
                let mut normalized_inputs = Vec::with_capacity(inputs.len());
                for input in inputs {
                    let input_plan = builder.texture(input);
                    let needs_normalization = multi_input
                        && (input_plan.domain != primary_plan.domain
                            || input_plan.width != primary_plan.width
                            || input_plan.height != primary_plan.height
                            || input_plan.working_space != program.program.working_space
                            || input_plan.origin != primary_plan.origin);
                    if !needs_normalization {
                        normalized_inputs.push(input);
                        continue;
                    }
                    let normalized = builder.add_texture_with_layout(
                        GraphTextureSource::Intermediate,
                        primary_plan.domain,
                        primary_plan.width,
                        primary_plan.height,
                        program.program.working_space,
                    )?;
                    let normalized_damage = output_damage.expand_clamped_xy(
                        step.stage_footprint.sample_radius_x,
                        step.stage_footprint.sample_radius_y,
                        primary_plan.domain,
                    );
                    builder.add_pass(
                        RenderPassKind::NormalizeInput,
                        vec![input],
                        Some(normalized),
                        normalized_damage,
                        instance.id,
                        instance.anchor,
                        None,
                        instance.anchor_scope,
                    )?;
                    let normalize_pass = builder
                        .passes
                        .last_mut()
                        .expect("input normalization pass was appended");
                    normalize_pass.color_conversion =
                        color_conversion(input_plan.working_space, program.program.working_space);
                    normalize_pass.visual_group = visual_group;
                    normalized_inputs.push(normalized);
                }
                let inputs = normalized_inputs;
                let primary_input =
                    inputs
                        .first()
                        .copied()
                        .ok_or(RenderGraphCompileError::InvalidGraph(
                            EffectValidationError::MissingInputNode(node.id),
                        ))?;
                let input_plan = builder.texture(primary_input);
                let output_domain = if uses_precomputed_backdrop {
                    capture_damage.bounding_rect().unwrap_or(output_bounds)
                } else {
                    input_plan.domain
                };
                let output_width = if uses_precomputed_backdrop {
                    output_domain.width
                } else {
                    input_plan.width
                };
                let output_height = if uses_precomputed_backdrop {
                    output_domain.height
                } else {
                    input_plan.height
                };
                let output = builder.add_texture_with_layout(
                    GraphTextureSource::Intermediate,
                    output_domain,
                    output_width,
                    output_height,
                    program.program.working_space,
                )?;
                let kind = match node.kind {
                    EffectNodeKind::Blend(_) => RenderPassKind::Blend,
                    EffectNodeKind::Mask(_) => RenderPassKind::Mask,
                    _ => RenderPassKind::Fragment,
                };
                builder.add_stage_pass(
                    kind,
                    inputs,
                    Some(output),
                    output_damage.clone(),
                    instance.id,
                    instance.anchor,
                    node.kind.clone(),
                    instance.anchor_scope,
                )?;
                builder
                    .passes
                    .last_mut()
                    .expect("stage pass was appended")
                    .parameter_block = instance.parameter_block.clone();
                builder
                    .passes
                    .last_mut()
                    .expect("stage pass was appended")
                    .color_conversion = if multi_input {
                    EffectColorConversion::None
                } else {
                    color_conversion(input_plan.working_space, program.program.working_space)
                };
                builder
                    .passes
                    .last_mut()
                    .expect("stage pass was appended")
                    .visual_group = visual_group;
                store_output(&mut outputs, slot, output)?;
            }
        }
    }

    let final_texture = outputs
        .get(program.lowering.output_slot)
        .copied()
        .flatten()
        .ok_or(RenderGraphCompileError::InvalidGraph(
            EffectValidationError::MissingOutputNode,
        ))?;
    let kind = match instance.anchor {
        EffectAnchor::OutputPostProcess => RenderPassKind::OutputPostProcess,
        EffectAnchor::BeforeSurface(_)
        | EffectAnchor::ReplaceSurface(_)
        | EffectAnchor::AfterSurface(_) => RenderPassKind::Composite,
    };
    let composite = builder.add_pass(
        kind,
        vec![final_texture],
        Some(output_texture),
        output_damage.clone(),
        instance.id,
        instance.anchor,
        None,
        instance.anchor_scope,
    )?;
    let final_working_space = builder.texture(final_texture).working_space;
    let encode_output = final_working_space == EffectWorkingSpace::LinearSrgb;
    let final_pass = builder
        .passes
        .last_mut()
        .expect("final composite pass was appended");
    final_pass.alpha_mode = program.program.alpha_mode;
    final_pass.coverage = matches!(
        kind,
        RenderPassKind::Composite | RenderPassKind::OutputPostProcess
    )
    .then(|| instance.coverage.clone())
    .flatten()
    .filter(EffectCoverage::is_enabled);
    final_pass.color_conversion =
        color_conversion(final_working_space, EffectWorkingSpace::OutputEncodedSrgb);
    final_pass.encode_output =
        encode_output || final_pass.color_conversion == EffectColorConversion::EncodeLinearToSrgb;
    final_pass.visual_group = visual_group;
    final_pass.composite_opacity = instance.composite_opacity;
    final_pass.visible_clip_fallback =
        output_clip_fallback.map(|fallback| (fallback.input_rect_count, fallback.clip_rect_count));
    Ok(composite)
}

fn color_conversion(
    input: EffectWorkingSpace,
    output: EffectWorkingSpace,
) -> EffectColorConversion {
    match (input, output) {
        (EffectWorkingSpace::OutputEncodedSrgb, EffectWorkingSpace::LinearSrgb) => {
            EffectColorConversion::DecodeSrgbToLinear
        }
        (EffectWorkingSpace::LinearSrgb, EffectWorkingSpace::OutputEncodedSrgb) => {
            EffectColorConversion::EncodeLinearToSrgb
        }
        _ => EffectColorConversion::None,
    }
}

fn scaled_dimension(value: u32, scale: f32) -> u32 {
    (f64::from(value) * f64::from(scale)).ceil().max(1.0) as u32
}

fn ceil_div(value: u32, divisor: u32) -> u32 {
    value.saturating_add(divisor.saturating_sub(1)) / divisor.max(1)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::compositor::{
        EffectAnchor, EffectAnchorScope, EffectSceneOrder, ResolvedEffectInstance,
        ResolvedEffectScene,
    };
    use crate::effects::*;

    fn blur_scene() -> (ResolvedEffectScene, EffectRegistry) {
        blur_scene_with_region(EffectRegion::from_rect(
            EffectRect::new(100, 80, 320, 180).unwrap(),
        ))
    }

    fn expected_conservative_capture_domain(
        registry: &EffectRegistry,
        program: EffectProgramId,
        region: &EffectRegion,
        output_bounds: EffectRect,
    ) -> EffectRect {
        let footprint = registry
            .get(program)
            .expect("blur program is registered")
            .aggregate_footprint;
        let effect_bounds = region.bounding_rect().expect("blur region is non-empty");
        let output_left = i64::from(output_bounds.x);
        let output_top = i64::from(output_bounds.y);
        let output_right = output_left + i64::from(output_bounds.width);
        let output_bottom = output_top + i64::from(output_bounds.height);
        let left =
            (i64::from(effect_bounds.x) - i64::from(footprint.sample_radius_x)).max(output_left);
        let top =
            (i64::from(effect_bounds.y) - i64::from(footprint.sample_radius_y)).max(output_top);
        let right = (i64::from(effect_bounds.x)
            + i64::from(effect_bounds.width)
            + i64::from(footprint.sample_radius_x))
        .min(output_right);
        let bottom = (i64::from(effect_bounds.y)
            + i64::from(effect_bounds.height)
            + i64::from(footprint.sample_radius_y))
        .min(output_bottom);
        assert!(
            right > left && bottom > top,
            "capture intersects output bounds"
        );
        EffectRect::new(
            i32::try_from(left).expect("capture x fits i32"),
            i32::try_from(top).expect("capture y fits i32"),
            u32::try_from(right - left).expect("capture width fits u32"),
            u32::try_from(bottom - top).expect("capture height fits u32"),
        )
        .expect("capture domain is valid")
    }

    fn blur_scene_with_region(region: EffectRegion) -> (ResolvedEffectScene, EffectRegistry) {
        blur_scene_with_region_and_scale(region, 1.0)
    }

    fn blur_scene_with_region_and_scale(
        region: EffectRegion,
        scale: f32,
    ) -> (ResolvedEffectScene, EffectRegistry) {
        let source = EffectNodeId::new(1).unwrap();
        let blur = EffectNodeId::new(2).unwrap();
        let program = EffectProgram {
            id: EffectProgramId::new(1).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::Backdrop),
                EffectNode::dual_kawase(
                    blur,
                    source,
                    DualKawaseBlurSpec::new(4.0, 2, scale).unwrap(),
                ),
            ],
            output: blur,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Opaque,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        };
        let validated = validate_effect_program(program).unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(validated).unwrap();
        let instance = ResolvedEffectInstance {
            stable_backdrop_signature: None,
            composite_opacity: None,
            id: EffectInstanceId::new(1).unwrap(),
            program: EffectProgramId::new(1).unwrap(),
            anchor: EffectAnchor::BeforeSurface(1),
            target_bounds: region.bounding_rect().unwrap(),
            region,
            parameter_block: EffectParameterBlock::default(),
            coverage: None,
            signature: 7,
            frame_demand: EffectFrameDemand::OnDamage,
            visual_group: None,
            anchor_scope: EffectAnchorScope::VisualGroup,
            backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
            scene_order: EffectSceneOrder::for_anchor(EffectAnchor::BeforeSurface(1)),
        };
        (ResolvedEffectScene::new(1, vec![instance]), registry)
    }

    fn separated_blur_scene() -> (ResolvedEffectScene, EffectRegistry) {
        let (scene, registry) = blur_scene();
        let first = scene.instances[0].clone();
        let mut second = first.clone();
        second.id = EffectInstanceId::new(2).unwrap();
        second.region = EffectRegion::from_rect(EffectRect::new(1200, 80, 320, 180).unwrap());
        second.target_bounds = second.region.bounding_rect().unwrap();
        (ResolvedEffectScene::new(1, vec![first, second]), registry)
    }

    fn test_instance(
        program: EffectProgramId,
        id: u64,
        region: EffectRegion,
    ) -> ResolvedEffectInstance {
        ResolvedEffectInstance {
            stable_backdrop_signature: None,
            composite_opacity: None,
            id: EffectInstanceId::new(id).expect("test instance id is non-zero"),
            program,
            anchor: EffectAnchor::OutputPostProcess,
            target_bounds: region.bounding_rect().expect("test effect bounds"),
            region,
            parameter_block: EffectParameterBlock::default(),
            coverage: None,
            signature: id,
            frame_demand: EffectFrameDemand::OnDamage,
            visual_group: None,
            anchor_scope: EffectAnchorScope::VisualGroup,
            backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
            scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
        }
    }

    fn target_content_registry() -> EffectRegistry {
        let source = EffectNodeId::new(1).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(14).unwrap(),
            nodes: vec![EffectNode::source(source, EffectSource::TargetContent)],
            output: source,
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        registry
    }

    fn synthesized_builtin_blur_scene(count: usize) -> (ResolvedEffectScene, EffectRegistry) {
        let program = builtin_background_blur_program();
        let program_id = program.program.id;
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let mut instances = Vec::with_capacity(count);
        for index in 0..count {
            let id = u64::try_from(index + 1).unwrap();
            let surface = u32::try_from(index + 10).unwrap();
            let region = EffectRegion::from_rect(
                EffectRect::new(30 + i32::try_from(index).unwrap() * 120, 40, 80, 60).unwrap(),
            );
            instances.push(ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(id).unwrap(),
                program: program_id,
                anchor: EffectAnchor::BeforeSurface(surface),
                target_bounds: region.bounding_rect().unwrap(),
                region,
                parameter_block: EffectParameterBlock::default(),
                coverage: None,
                signature: id,
                frame_demand: EffectFrameDemand::OnDamage,
                visual_group: Some(crate::compositor::VisualGroupId::new(1).unwrap()),
                anchor_scope: EffectAnchorScope::VisualGroup,
                backdrop_reuse: crate::compositor::EffectBackdropReuse::PrecomputedWindowCandidate,
                scene_order: EffectSceneOrder {
                    group_order: 0,
                    surface_order: u32::try_from(index * 10 + 10).unwrap(),
                    phase: 0,
                },
            });
        }
        (ResolvedEffectScene::new(1, instances), registry)
    }

    fn full_test_damage(bounds: EffectRect) -> EffectRegion {
        EffectRegion::from_rect(bounds)
    }

    #[test]
    fn precomputed_policy_off_keeps_exact_per_instance_graph() {
        let (scene, registry) = synthesized_builtin_blur_scene(15);
        let bounds = EffectRect::new(0, 0, 2_400, 600).unwrap();
        let variants = compile_frame_execution_variants(
            &scene,
            &full_test_damage(bounds),
            bounds,
            &registry,
            false,
        )
        .unwrap();
        let FrameExecutionPlan::EffectGraph(exact) = variants.exact else {
            panic!("visible blur instances compile to an effect graph");
        };
        assert!(variants.precomputed_graph.is_none());
        assert!(variants.precomputed_backdrop.is_none());
        assert_eq!(
            exact
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
                .count(),
            15
        );
        assert_eq!(
            exact
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::DualKawaseDownsample)
                .count(),
            45
        );
        assert_eq!(
            exact
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
                .count(),
            45
        );
        assert_eq!(
            exact
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::Fragment)
                .count(),
            15
        );
        assert_eq!(
            exact
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::Composite)
                .count(),
            15
        );
        assert_eq!(
            exact
                .passes
                .iter()
                .filter(|pass| pass.final_kawase_upsample)
                .count(),
            15
        );
        for pass in &exact.passes {
            let last_instance_upsample = exact.passes.iter().rev().find(|candidate| {
                candidate.instance == pass.instance
                    && candidate.kind == RenderPassKind::DualKawaseUpsample
            });
            assert_eq!(
                pass.final_kawase_upsample,
                pass.kind == RenderPassKind::DualKawaseUpsample
                    && last_instance_upsample.is_some_and(|last| last.id == pass.id),
                "pass {} has incorrect final-Up2 metadata",
                pass.id.get()
            );
        }
    }

    #[test]
    fn precomputed_candidates_share_earliest_baseline_and_keep_local_material_domains() {
        let (mut scene, registry) = synthesized_builtin_blur_scene(15);
        // Keep each backdrop beyond the sampling reach of the earlier blurs.
        for (index, instance) in scene.instances.iter_mut().enumerate() {
            let rect = EffectRect::new(30 + index as i32 * 400, 40, 80, 60).unwrap();
            instance.region = EffectRegion::from_rect(rect);
            instance.target_bounds = rect;
        }
        let bounds = EffectRect::new(0, 0, 6_000, 600).unwrap();
        let variants = compile_frame_execution_variants(
            &scene,
            &full_test_damage(bounds),
            bounds,
            &registry,
            true,
        )
        .unwrap();
        let plan = variants.precomputed_backdrop.unwrap();
        let graph = variants.precomputed_graph.unwrap();
        assert_eq!(plan.baseline_instance, scene.instances[0].id);
        assert_eq!(plan.baseline_anchor, scene.instances[0].anchor);
        assert_eq!(plan.baseline_scene_order, scene.instances[0].scene_order);
        assert_eq!(plan.capture_domain, bounds);
        assert_eq!(plan.build_passes, 7);
        assert_eq!(plan.consumers.len(), 15);
        let build = compile_precomputed_backdrop_build(&plan, bounds);
        assert_eq!(build.stages.len(), 7);
        assert_eq!(
            build.stages,
            [
                PrecomputedBackdropBuildStage::SceneCaptureReplay,
                PrecomputedBackdropBuildStage::KawaseDownsample {
                    level: 1,
                    width: 3_000,
                    height: 300,
                },
                PrecomputedBackdropBuildStage::KawaseDownsample {
                    level: 2,
                    width: 1_500,
                    height: 150,
                },
                PrecomputedBackdropBuildStage::KawaseDownsample {
                    level: 3,
                    width: 750,
                    height: 75,
                },
                PrecomputedBackdropBuildStage::KawaseUpsample {
                    level: 1,
                    width: 1_500,
                    height: 150,
                },
                PrecomputedBackdropBuildStage::KawaseUpsample {
                    level: 2,
                    width: 3_000,
                    height: 300,
                },
                PrecomputedBackdropBuildStage::KawaseUpsample {
                    level: 3,
                    width: 6_000,
                    height: 600,
                },
            ]
        );
        assert_eq!(build.capture.domain, bounds);
        assert_eq!(build.capture.width, bounds.width);
        assert_eq!(build.capture.height, bounds.height);
        assert_eq!(
            build.capture.working_space,
            EffectWorkingSpace::OutputEncodedSrgb
        );
        assert_eq!(build.working_space, EffectWorkingSpace::LinearSrgb);
        assert!(plan.consumers.iter().all(|consumer| {
            graph.textures.iter().any(|texture| {
                texture.id == consumer.texture
                    && texture.source == GraphTextureSource::PrecomputedBackdrop
                    && texture.domain == bounds
                    && texture.working_space == EffectWorkingSpace::LinearSrgb
            })
        }));
        assert_eq!(
            graph
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
                .count(),
            0
        );
        assert_eq!(
            graph
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::DualKawaseDownsample)
                .count(),
            0
        );
        assert_eq!(
            graph
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
                .count(),
            0
        );
        assert_eq!(
            graph
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::Fragment)
                .count(),
            15
        );
        assert_eq!(
            graph
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::Composite)
                .count(),
            15
        );
        for pass in graph
            .passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::Fragment)
        {
            let output = pass.output.unwrap();
            let texture = graph
                .textures
                .iter()
                .find(|texture| texture.id == output)
                .unwrap();
            assert_ne!(texture.domain, bounds);
            assert_eq!(texture.domain.width, texture.width);
            assert_eq!(texture.domain.height, texture.height);
        }
    }

    #[test]
    fn overlapping_earlier_exact_effect_disables_shared_baseline() {
        let (mut scene, registry) = synthesized_builtin_blur_scene(3);
        let bounds = EffectRect::new(0, 0, 2_400, 600).unwrap();
        scene.instances[0].backdrop_reuse = crate::compositor::EffectBackdropReuse::Exact;
        for (instance, rect) in scene.instances.iter_mut().zip([
            EffectRect::new(145, 40, 80, 60).unwrap(),
            EffectRect::new(160, 40, 80, 60).unwrap(),
            EffectRect::new(290, 40, 80, 60).unwrap(),
        ]) {
            instance.region = EffectRegion::from_rect(rect);
            instance.target_bounds = rect;
        }

        let variants = compile_frame_execution_variants(
            &scene,
            &full_test_damage(bounds),
            bounds,
            &registry,
            true,
        )
        .unwrap();
        let FrameExecutionPlan::EffectGraph(exact) = &variants.exact else {
            panic!("visible blur instances compile to an exact effect graph");
        };
        let earlier_composite = exact
            .passes
            .iter()
            .find(|pass| {
                pass.instance == scene.instances[0].id && pass.kind == RenderPassKind::Composite
            })
            .expect("earlier exact effect has a composite pass");
        let baseline_capture = exact
            .passes
            .iter()
            .find(|pass| {
                pass.instance == scene.instances[1].id && pass.kind == RenderPassKind::SceneCapture
            })
            .expect("earliest candidate has an exact SceneCapture");
        assert!(
            baseline_capture
                .checkpoint_dependencies
                .contains(&earlier_composite.id)
        );
        assert!(variants.precomputed_backdrop.is_none());
        assert!(variants.precomputed_graph.is_none());
    }

    #[test]
    fn non_overlapping_earlier_exact_effect_keeps_shared_baseline() {
        let (mut scene, registry) = synthesized_builtin_blur_scene(3);
        let bounds = EffectRect::new(0, 0, 2_400, 600).unwrap();
        scene.instances[0].backdrop_reuse = crate::compositor::EffectBackdropReuse::Exact;
        for (instance, rect) in scene.instances.iter_mut().zip([
            EffectRect::new(20, 40, 80, 60).unwrap(),
            EffectRect::new(900, 40, 80, 60).unwrap(),
            EffectRect::new(1_500, 40, 80, 60).unwrap(),
        ]) {
            instance.region = EffectRegion::from_rect(rect);
            instance.target_bounds = rect;
        }

        let variants = compile_frame_execution_variants(
            &scene,
            &full_test_damage(bounds),
            bounds,
            &registry,
            true,
        )
        .unwrap();
        let FrameExecutionPlan::EffectGraph(exact) = &variants.exact else {
            panic!("visible blur instances compile to an exact effect graph");
        };
        let baseline_capture = exact
            .passes
            .iter()
            .find(|pass| {
                pass.instance == scene.instances[1].id && pass.kind == RenderPassKind::SceneCapture
            })
            .expect("earliest candidate has an exact SceneCapture");
        assert!(baseline_capture.checkpoint_dependencies.is_empty());
        let plan = variants
            .precomputed_backdrop
            .expect("unrelated exact work does not disable a safe baseline");
        assert_eq!(plan.baseline_instance, scene.instances[1].id);
    }

    #[test]
    fn one_candidate_creates_shared_plan_but_exact_blur_does_not() {
        let bounds = EffectRect::new(0, 0, 800, 600).unwrap();
        let (one, registry) = synthesized_builtin_blur_scene(1);
        let one = compile_frame_execution_variants(
            &one,
            &full_test_damage(bounds),
            bounds,
            &registry,
            true,
        )
        .unwrap();
        assert_eq!(one.eligible_instances, 1);
        assert!(one.precomputed_backdrop.is_some());

        let (mut client, registry) = synthesized_builtin_blur_scene(1);
        client.instances[0].backdrop_reuse = crate::compositor::EffectBackdropReuse::Exact;
        let client = compile_frame_execution_variants(
            &client,
            &full_test_damage(bounds),
            bounds,
            &registry,
            true,
        )
        .unwrap();
        assert_eq!(client.eligible_instances, 0);
        assert!(client.precomputed_backdrop.is_none());
    }

    #[test]
    fn shared_consumer_stages_read_the_window_crop_of_the_backdrop() {
        let bounds = EffectRect::new(0, 0, 800, 600).unwrap();
        let (mut scene, registry) = synthesized_builtin_blur_scene(1);
        let window = EffectRect::new(120, 80, 300, 200).unwrap();
        scene.instances[0].region = EffectRegion::from_rect(window);
        scene.instances[0].target_bounds = window;
        let variants = compile_frame_execution_variants(
            &scene,
            &full_test_damage(bounds),
            bounds,
            &registry,
            true,
        )
        .unwrap();
        let graph = variants
            .precomputed_graph
            .expect("one candidate selects the shared graph");
        let texture = |id: GraphTextureId| {
            graph
                .textures
                .iter()
                .find(|texture| texture.id == id)
                .expect("pass texture is planned")
        };
        let crop = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::NormalizeInput)
            .expect("the full-output backdrop is cropped before the material stage");
        assert_eq!(
            texture(crop.inputs[0]).source,
            GraphTextureSource::PrecomputedBackdrop
        );
        let fragments = graph
            .passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::Fragment)
            .collect::<Vec<_>>();
        assert!(!fragments.is_empty());
        for pass in fragments {
            let output = texture(pass.output.expect("fragment pass has an output"));
            let input = texture(pass.inputs[0]);
            assert_eq!(input.domain, output.domain);
            assert_ne!(input.source, GraphTextureSource::PrecomputedBackdrop);
        }
    }

    #[test]
    fn precomputed_eligibility_rejects_non_window_and_noncanonical_effects() {
        let (scene, registry) = synthesized_builtin_blur_scene(2);
        let candidate = &scene.instances[0];
        let builtin = registry
            .get(builtin_background_blur_program_id())
            .expect("test registry contains canonical built-in blur");

        assert!(precomputed_window_blur_instance(candidate));
        assert!(canonical_builtin_blur_spec(builtin).is_some());

        let mut covered = candidate.clone();
        covered.coverage = Some(EffectCoverage::default());
        assert!(precomputed_window_blur_instance(&covered));

        let mut resize_stable = candidate.clone();
        resize_stable.stable_backdrop_signature = Some(1);
        assert!(!precomputed_window_blur_instance(&resize_stable));

        let mut output_post_process = candidate.clone();
        output_post_process.anchor = EffectAnchor::OutputPostProcess;
        assert!(!precomputed_window_blur_instance(&output_post_process));

        let mut target_content = builtin.clone();
        target_content.program.nodes[0].kind = EffectNodeKind::Source(EffectSource::TargetContent);
        assert!(canonical_builtin_blur_spec(&target_content).is_none());

        let mut trusted_custom = builtin.clone();
        trusted_custom.program.id = EffectProgramId::new(900).unwrap();
        assert!(canonical_builtin_blur_spec(&trusted_custom).is_none());

        let mut continuous = builtin.clone();
        continuous.program.frame_demand = EffectFrameDemand::Continuous;
        assert!(canonical_builtin_blur_spec(&continuous).is_none());
    }

    #[test]
    fn mixed_client_blur_keeps_its_causal_capture_between_shared_consumers() {
        let (mut scene, registry) = synthesized_builtin_blur_scene(3);
        scene.instances[1].backdrop_reuse = crate::compositor::EffectBackdropReuse::Exact;
        let independent = EffectRect::new(650, 40, 80, 60).unwrap();
        scene.instances[2].region = EffectRegion::from_rect(independent);
        scene.instances[2].target_bounds = independent;
        let bounds = EffectRect::new(0, 0, 800, 600).unwrap();
        let variants = compile_frame_execution_variants(
            &scene,
            &full_test_damage(bounds),
            bounds,
            &registry,
            true,
        )
        .unwrap();
        let shared = variants.precomputed_backdrop.unwrap();
        let graph = variants.precomputed_graph.unwrap();
        assert_eq!(shared.consumers.len(), 2);
        let exact_client = scene.instances[1].id;
        let client_capture = graph
            .passes
            .iter()
            .find(|pass| pass.instance == exact_client && pass.kind == RenderPassKind::SceneCapture)
            .unwrap();
        assert_eq!(
            client_capture.checkpoint_dependencies,
            vec![
                graph
                    .passes
                    .iter()
                    .find(|pass| {
                        pass.instance == scene.instances[0].id
                            && pass.kind == RenderPassKind::Composite
                    })
                    .unwrap()
                    .id
            ]
        );
        assert!(graph.passes.iter().any(|pass| {
            pass.instance == exact_client && pass.kind == RenderPassKind::DualKawaseDownsample
        }));
        assert!(graph.passes.iter().any(|pass| {
            pass.instance == scene.instances[2].id && pass.kind == RenderPassKind::Composite
        }));
        assert!(!graph.passes.iter().any(|pass| {
            pass.instance == scene.instances[2].id && pass.kind == RenderPassKind::SceneCapture
        }));
    }

    #[test]
    fn precomputed_external_texture_is_not_a_conservative_missing_producer() {
        let (scene, registry) = synthesized_builtin_blur_scene(2);
        let bounds = EffectRect::new(0, 0, 800, 600).unwrap();
        let variants = compile_frame_execution_variants(
            &scene,
            &full_test_damage(bounds),
            bounds,
            &registry,
            true,
        )
        .unwrap();
        let graph = variants.precomputed_graph.unwrap();
        let demand = plan_effect_execution_demand(&graph, &full_test_damage(bounds), false);
        assert!(!demand.is_conservative_full());
        assert!(
            demand
                .instances
                .iter()
                .all(|instance| { !demand.instance_is_conservative_full(instance.id) })
        );
    }

    fn fused_local_stage_scene(instance_count: usize) -> (ResolvedEffectScene, EffectRegistry) {
        let source = EffectNodeId::new(1).unwrap();
        let matrix = EffectNodeId::new(2).unwrap();
        let tint = EffectNodeId::new(3).unwrap();
        let mut nodes = vec![
            EffectNode::source(source, EffectSource::Backdrop),
            EffectNode::color_matrix(
                matrix,
                source,
                ColorMatrixSpec {
                    matrix: [
                        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
                        1.0,
                    ],
                    bias: [0.0; 4],
                },
            )
            .unwrap(),
            EffectNode::tint(tint, matrix, TintSpec::WHITE),
        ];
        let custom = EffectNodeId::new(4).unwrap();
        nodes.push(
            EffectNode::custom_fragment(
                custom,
                tint,
                CustomFragmentSpec {
                    shader: ShaderModuleId::new(12).unwrap(),
                    declared_footprint: EffectFootprint::symmetric(0),
                    uniforms: Vec::new(),
                    auxiliary_inputs: Vec::new(),
                },
            )
            .unwrap(),
        );
        let output = custom;
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(13).unwrap(),
            nodes,
            output,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Opaque,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let instances = (0..instance_count)
            .map(|index| {
                let region = EffectRegion::from_rect(
                    EffectRect::new(10 + (index as i32) * 40, 10, 20, 20)
                        .expect("test effect region"),
                );
                ResolvedEffectInstance {
                    stable_backdrop_signature: None,
                    composite_opacity: None,
                    id: EffectInstanceId::new(
                        u64::try_from(index + 1).expect("test instance id fits"),
                    )
                    .expect("test instance id is non-zero"),
                    program: EffectProgramId::new(13).unwrap(),
                    anchor: EffectAnchor::OutputPostProcess,
                    target_bounds: region.bounding_rect().unwrap(),
                    region,
                    parameter_block: EffectParameterBlock::default(),
                    coverage: None,
                    signature: u64::try_from(index + 1).expect("test signature fits"),
                    frame_demand: EffectFrameDemand::OnDamage,
                    visual_group: None,
                    anchor_scope: EffectAnchorScope::VisualGroup,
                    backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                    scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
                }
            })
            .collect();
        (ResolvedEffectScene::new(1, instances), registry)
    }

    fn lifetime_texture(
        id: u16,
        first_use: Option<u16>,
        last_use: Option<u16>,
        source: GraphTextureSource,
    ) -> GraphTexturePlan {
        GraphTexturePlan {
            id: GraphTextureId::new(id).expect("test texture id must be non-zero"),
            source,
            width: 1,
            height: 1,
            domain: EffectRect::new(0, 0, 1, 1).expect("test texture domain"),
            working_space: EffectWorkingSpace::LinearSrgb,
            origin: GraphTextureOrigin::BottomLeft,
            first_use: first_use
                .map(|value| GraphPassId::new(value).expect("test pass id must be non-zero")),
            last_use: last_use
                .map(|value| GraphPassId::new(value).expect("test pass id must be non-zero")),
        }
    }

    fn test_pass(id: u16) -> CompiledRenderPass {
        CompiledRenderPass {
            composite_opacity: None,
            id: GraphPassId::new(id).expect("test pass id must be non-zero"),
            kind: RenderPassKind::Fragment,
            final_kawase_upsample: false,
            inputs: Vec::new(),
            output: None,
            damage: EffectRegion::empty(),
            instance: EffectInstanceId::new(1).expect("test instance id must be non-zero"),
            anchor: EffectAnchor::OutputPostProcess,
            blur_radius: None,
            stage: None,
            fused_stages: Vec::new(),
            parameter_block: EffectParameterBlock::default(),
            coverage: None,
            alpha_mode: EffectAlphaMode::Preserve,
            encode_output: false,
            color_conversion: EffectColorConversion::None,
            checkpoint_dependencies: Vec::new(),
            visual_group: None,
            anchor_scope: EffectAnchorScope::VisualGroup,
            visible_clip_fallback: None,
            terminal_kawase: None,
        }
    }

    #[test]
    fn analytic_coverage_is_attached_only_to_final_composite() {
        let (scene, registry) = blur_scene();
        let mut instance = scene.instances[0].clone();
        instance.coverage = Some(EffectCoverage {
            opacity: 1.0,
            rounded_rect: Some(EffectCoverageRoundedRect {
                x: 100.25,
                y: 80.5,
                width: 72.0,
                height: 34.0,
                radius: 17.0,
            }),
            triangle: Some(EffectCoverageTriangle {
                a: [128.0, 110.0],
                b: [142.0, 110.0],
                c: [135.0, 120.0],
            }),
        });
        let region = instance.region.clone();
        let scene = ResolvedEffectScene::new(2, vec![instance.clone()]);
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("effect scene must compile to a render graph");
        };
        let instance_passes = graph
            .passes
            .iter()
            .filter(|pass| pass.instance == instance.id)
            .collect::<Vec<_>>();
        assert!(
            instance_passes.iter().any(|pass| {
                pass.kind == RenderPassKind::SceneCapture && pass.coverage.is_none()
            })
        );
        assert!(instance_passes.iter().any(|pass| {
            pass.kind == RenderPassKind::DualKawaseDownsample && pass.coverage.is_none()
        }));
        assert!(instance_passes.iter().any(|pass| {
            pass.kind == RenderPassKind::DualKawaseUpsample && pass.coverage.is_none()
        }));
        assert!(instance_passes.iter().any(|pass| {
            pass.kind == RenderPassKind::Composite
                && pass.coverage.as_ref() == instance.coverage.as_ref()
        }));
        assert!(
            instance_passes
                .iter()
                .all(|pass| { pass.kind == RenderPassKind::Composite || pass.coverage.is_none() })
        );

        let (legacy_scene, legacy_registry) = blur_scene();
        let legacy_region = legacy_scene.instances[0].region.clone();
        let FrameExecutionPlan::EffectGraph(legacy_graph) = compile_frame_execution_plan(
            &legacy_scene,
            &legacy_region,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &legacy_registry,
        )
        .unwrap() else {
            panic!("legacy effect scene must compile to a render graph");
        };
        assert!(
            legacy_graph
                .passes
                .iter()
                .all(|pass| pass.coverage.is_none())
        );
        let legacy_composite = legacy_graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Composite)
            .unwrap();
        assert_eq!(legacy_composite.alpha_mode, EffectAlphaMode::Opaque);

        let mut post_process = legacy_scene.instances[0].clone();
        post_process.anchor = EffectAnchor::OutputPostProcess;
        post_process.scene_order = EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess);
        post_process.coverage = instance.coverage.clone();
        let post_process_scene = ResolvedEffectScene::new(3, vec![post_process.clone()]);
        let FrameExecutionPlan::EffectGraph(post_process_graph) = compile_frame_execution_plan(
            &post_process_scene,
            &post_process.region,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &legacy_registry,
        )
        .unwrap() else {
            panic!("post-process effect scene must compile to a render graph");
        };
        let output_pass = post_process_graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::OutputPostProcess)
            .unwrap();
        assert_eq!(output_pass.coverage, post_process.coverage);
        assert!(post_process_graph.passes.iter().all(|pass| {
            pass.kind == RenderPassKind::OutputPostProcess || pass.coverage.is_none()
        }));
    }

    fn sampling_texture(
        id: u16,
        source: GraphTextureSource,
        domain: EffectRect,
        width: u32,
        height: u32,
    ) -> GraphTexturePlan {
        GraphTexturePlan {
            id: GraphTextureId::new(id).expect("test texture id must be non-zero"),
            source,
            width,
            height,
            domain,
            working_space: EffectWorkingSpace::LinearSrgb,
            origin: GraphTextureOrigin::BottomLeft,
            first_use: None,
            last_use: None,
        }
    }

    fn sampling_pass(
        id: u16,
        kind: RenderPassKind,
        input: GraphTextureId,
        output: GraphTextureId,
        radius: f32,
    ) -> CompiledRenderPass {
        let mut pass = test_pass(id);
        pass.kind = kind;
        pass.inputs = vec![input];
        pass.output = Some(output);
        pass.blur_radius = Some(radius);
        pass
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the independent oracle spells out each coordinate-space input"
    )]
    fn reference_output_center_to_input_texel(
        output_center: f64,
        output_origin: i32,
        output_domain_size: u32,
        output_size: u32,
        input_origin: i32,
        input_domain_size: u32,
        input_size: u32,
        logical_mapping: bool,
    ) -> f64 {
        if logical_mapping {
            let logical_position = f64::from(output_origin)
                + output_center * f64::from(output_domain_size) / f64::from(output_size);
            (logical_position - f64::from(input_origin)) * f64::from(input_size)
                / f64::from(input_domain_size)
                - 0.5
        } else {
            output_center * f64::from(input_size) / f64::from(output_size) - 0.5
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the independent oracle spells out each sampling-space input"
    )]
    fn reference_sampled_texels(
        kind: RenderPassKind,
        output_coverage: GraphTexturePhysicalRect,
        output: &GraphTexturePlan,
        input: &GraphTexturePlan,
        radius_x: f64,
        radius_y: f64,
        logical_mapping: bool,
        linear_filter_support: bool,
    ) -> BTreeSet<(u32, u32)> {
        let offsets = match kind {
            RenderPassKind::DualKawaseDownsample => vec![
                (radius_x, radius_y),
                (-radius_x, -radius_y),
                (radius_x, -radius_y),
                (-radius_x, radius_y),
            ],
            RenderPassKind::DualKawaseUpsample => vec![
                (0.0, 0.0),
                (radius_x, 0.0),
                (-radius_x, 0.0),
                (0.0, radius_y),
                (0.0, -radius_y),
            ],
            _ => vec![(0.0, 0.0)],
        };
        let mut sampled = BTreeSet::new();
        for output_y in output_coverage.top..output_coverage.bottom {
            for output_x in output_coverage.left..output_coverage.right {
                let center_x = reference_output_center_to_input_texel(
                    f64::from(output_x) + 0.5,
                    output.domain.x,
                    output.domain.width,
                    output.width,
                    input.domain.x,
                    input.domain.width,
                    input.width,
                    logical_mapping,
                );
                let center_y = reference_output_center_to_input_texel(
                    f64::from(output_y) + 0.5,
                    output.domain.y,
                    output.domain.height,
                    output.height,
                    input.domain.y,
                    input.domain.height,
                    input.height,
                    logical_mapping,
                );
                for (offset_x, offset_y) in &offsets {
                    let sample_x = center_x + offset_x;
                    let sample_y = center_y + offset_y;
                    let base_x = sample_x.floor() as i64;
                    let base_y = sample_y.floor() as i64;
                    let extra = if linear_filter_support { 1 } else { 0 };
                    for x_offset in 0..=extra {
                        for y_offset in 0..=extra {
                            let texel_x = base_x
                                .saturating_add(i64::from(x_offset))
                                .clamp(0, i64::from(input.width - 1))
                                as u32;
                            let texel_y = base_y
                                .saturating_add(i64::from(y_offset))
                                .clamp(0, i64::from(input.height - 1))
                                as u32;
                            sampled.insert((texel_x, texel_y));
                        }
                    }
                }
            }
        }
        sampled
    }

    fn physical_region_contains(
        region: &EffectRegion,
        texture: &GraphTexturePlan,
        x: u32,
        y: u32,
    ) -> bool {
        region.rects().iter().any(|rect| {
            logical_rect_to_physical_coverage(*rect, texture)
                .is_some_and(|coverage| coverage.contains(x, y))
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "coverage sweeps keep dimensions, origins, and mapping explicit"
    )]
    fn assert_sample_coverage(
        kind: RenderPassKind,
        input_width: u32,
        input_height: u32,
        output_width: u32,
        output_height: u32,
        output_origin: (i32, i32),
        input_origin: (i32, i32),
        logical_mapping: bool,
    ) {
        let input = sampling_texture(
            1,
            GraphTextureSource::CapturedScene,
            EffectRect::new(input_origin.0, input_origin.1, input_width, input_height)
                .expect("input domain"),
            input_width,
            input_height,
        );
        let output = sampling_texture(
            2,
            GraphTextureSource::Intermediate,
            EffectRect::new(output_origin.0, output_origin.1, input_width, input_height)
                .expect("output domain"),
            output_width,
            output_height,
        );
        let radius: f64 = match kind {
            RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample => 4.0,
            _ => 0.0,
        };
        let pass = sampling_pass(1, kind, input.id, output.id, radius as f32);
        let mut xs = if output_width <= 16 {
            (0..output_width).collect()
        } else {
            vec![0, output_width - 1, 1, output_width - 2]
        };
        let mut ys = if output_height <= 16 {
            (0..output_height).collect()
        } else {
            vec![0, output_height - 1, 1, output_height - 2]
        };
        xs.sort_unstable();
        xs.dedup();
        ys.sort_unstable();
        ys.dedup();

        for output_x in xs {
            for output_y in &ys {
                let demanded = physical_coverage_to_logical_rect(
                    GraphTexturePhysicalRect {
                        left: output_x,
                        top: *output_y,
                        right: output_x + 1,
                        bottom: *output_y + 1,
                    },
                    &output,
                )
                .map(EffectRegion::from_rect)
                .expect("edge output pixel has a logical cover");
                let output_coverage =
                    logical_rect_to_physical_coverage(demanded.rects()[0], &output)
                        .expect("logical output demand rasterizes");
                let expected = reference_sampled_texels(
                    kind,
                    output_coverage,
                    &output,
                    &input,
                    radius,
                    radius,
                    logical_mapping,
                    true,
                );
                let required = required_input_region(&pass, &demanded, &output, &input)
                    .expect("sampled edge maps to input demand");
                for (sampled_x, sampled_y) in expected {
                    assert!(
                        physical_region_contains(&required, &input, sampled_x, sampled_y),
                        "{kind:?} {input_width}x{input_height}->{output_width}x{output_height} at output ({output_x},{output_y}) misses input ({sampled_x},{sampled_y})"
                    );
                }
            }
        }
    }

    #[test]
    fn pass_position_map_uses_actual_maximum_id() {
        let passes = [1, 2, 4, 5].into_iter().map(test_pass).collect::<Vec<_>>();

        let position_by_id = build_pass_position_map(&passes);

        assert_eq!(position_by_id.len(), 6);
    }

    #[test]
    fn pass_position_map_preserves_high_gapped_ids() {
        let passes = [1, 3, 8].into_iter().map(test_pass).collect::<Vec<_>>();

        let position_by_id = build_pass_position_map(&passes);

        assert_eq!(position_by_id[1], Some(0));
        assert_eq!(position_by_id[3], Some(1));
        assert_eq!(position_by_id[8], Some(2));
        assert_eq!(position_by_id[2], None);
        assert_eq!(position_by_id[7], None);
    }

    fn fusion_candidate_builder(additional_input: bool, wrong_input: bool) -> GraphBuilder {
        let bounds = EffectRect::new(0, 0, 16, 16).expect("test bounds");
        let (mut builder, source) = GraphBuilder::new(bounds).expect("test graph builder");
        let first_output = builder
            .add_texture_with_layout(
                GraphTextureSource::Intermediate,
                bounds,
                bounds.width,
                bounds.height,
                EffectWorkingSpace::LinearSrgb,
            )
            .expect("first output texture");
        let second_output = builder
            .add_texture_with_layout(
                GraphTextureSource::Intermediate,
                bounds,
                bounds.width,
                bounds.height,
                EffectWorkingSpace::LinearSrgb,
            )
            .expect("second output texture");
        let unrelated = builder
            .add_texture_with_layout(
                GraphTextureSource::Intermediate,
                bounds,
                bounds.width,
                bounds.height,
                EffectWorkingSpace::LinearSrgb,
            )
            .expect("unrelated input texture");
        let instance = EffectInstanceId::new(1).expect("test instance id");
        let damage = EffectRegion::from_rect(bounds);
        let anchor = EffectAnchor::OutputPostProcess;
        let anchor_scope = EffectAnchorScope::VisualGroup;
        builder
            .add_stage_pass(
                RenderPassKind::Fragment,
                vec![source],
                Some(first_output),
                damage.clone(),
                instance,
                anchor,
                EffectNodeKind::ColorMatrix(ColorMatrixSpec::IDENTITY),
                anchor_scope,
            )
            .expect("first stage pass");
        let second_id = GraphPassId::new(2).expect("test second pass id");
        builder.touch(first_output, second_id);
        let second_inputs = if wrong_input {
            vec![unrelated]
        } else if additional_input {
            vec![first_output, unrelated]
        } else {
            vec![first_output]
        };
        builder
            .add_stage_pass(
                RenderPassKind::Fragment,
                second_inputs,
                Some(second_output),
                damage,
                instance,
                anchor,
                EffectNodeKind::Tint(TintSpec::WHITE),
                anchor_scope,
            )
            .expect("second stage pass");
        builder
    }

    #[test]
    fn fusion_accepts_exact_single_matching_input() {
        let mut builder = fusion_candidate_builder(false, false);

        fuse_compatible_local_stages(&mut builder);

        assert_eq!(builder.passes.len(), 1);
        assert_eq!(builder.passes[0].fused_stages.len(), 1);
    }

    #[test]
    fn fusion_rejects_additional_second_input() {
        let mut builder = fusion_candidate_builder(true, false);

        fuse_compatible_local_stages(&mut builder);

        assert_eq!(builder.passes.len(), 2);
    }

    #[test]
    fn fusion_rejects_wrong_single_input() {
        let mut builder = fusion_candidate_builder(false, true);

        fuse_compatible_local_stages(&mut builder);

        assert_eq!(builder.passes.len(), 2);
    }

    fn brute_force_peak(passes: &[CompiledRenderPass], textures: &[GraphTexturePlan]) -> usize {
        passes
            .iter()
            .enumerate()
            .map(|(current_position, _)| {
                textures
                    .iter()
                    .filter(|texture| {
                        texture.source == GraphTextureSource::Intermediate
                            && texture.first_use.zip(texture.last_use).is_some_and(
                                |(first, last)| {
                                    let first_position = passes
                                        .iter()
                                        .position(|pass| pass.id == first)
                                        .expect("reference lifetime first pass must survive");
                                    let last_position = passes
                                        .iter()
                                        .position(|pass| pass.id == last)
                                        .expect("reference lifetime last pass must survive");
                                    first_position <= current_position
                                        && current_position <= last_position
                                },
                            )
                    })
                    .count()
            })
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn interval_sweep_matches_brute_force_reference_fixtures() {
        let fixtures = [
            (
                1,
                vec![lifetime_texture(
                    1,
                    Some(1),
                    Some(1),
                    GraphTextureSource::Intermediate,
                )],
            ),
            (
                4,
                vec![
                    lifetime_texture(1, Some(1), Some(3), GraphTextureSource::Intermediate),
                    lifetime_texture(2, Some(2), Some(4), GraphTextureSource::Intermediate),
                ],
            ),
            (
                6,
                vec![
                    lifetime_texture(1, Some(1), Some(2), GraphTextureSource::Intermediate),
                    lifetime_texture(2, Some(4), Some(6), GraphTextureSource::Intermediate),
                ],
            ),
            (
                6,
                vec![
                    lifetime_texture(1, Some(1), Some(6), GraphTextureSource::Intermediate),
                    lifetime_texture(2, Some(2), Some(5), GraphTextureSource::Intermediate),
                    lifetime_texture(3, Some(3), Some(4), GraphTextureSource::Intermediate),
                ],
            ),
            (
                3,
                vec![
                    lifetime_texture(1, Some(2), Some(2), GraphTextureSource::Intermediate),
                    lifetime_texture(2, None, None, GraphTextureSource::Intermediate),
                    lifetime_texture(3, Some(1), Some(3), GraphTextureSource::Output),
                ],
            ),
        ];

        for (pass_count, textures) in fixtures {
            let passes = (1..=pass_count)
                .map(|id| test_pass(u16::try_from(id).expect("test pass count fits")))
                .collect::<Vec<_>>();
            assert_eq!(
                peak_live_intermediates(&passes, &textures),
                brute_force_peak(&passes, &textures),
                "fixture with {pass_count} passes"
            );
        }
    }

    #[test]
    fn post_fusion_peak_live_handles_gapped_ids_and_inclusive_lifetimes() {
        let fixtures = [
            (
                vec![1, 2, 4, 5],
                vec![lifetime_texture(
                    1,
                    Some(4),
                    Some(5),
                    GraphTextureSource::Intermediate,
                )],
                1,
            ),
            (
                vec![1, 3, 5],
                vec![lifetime_texture(
                    1,
                    Some(5),
                    Some(5),
                    GraphTextureSource::Intermediate,
                )],
                1,
            ),
            (
                vec![1, 3, 6, 8],
                vec![
                    lifetime_texture(1, Some(3), Some(6), GraphTextureSource::Intermediate),
                    lifetime_texture(2, Some(6), Some(6), GraphTextureSource::Intermediate),
                ],
                2,
            ),
        ];

        for (ids, textures, expected_peak) in fixtures {
            let passes = ids.into_iter().map(test_pass).collect::<Vec<_>>();
            assert_eq!(
                brute_force_peak(&passes, &textures),
                expected_peak,
                "semantic reference fixture should define the expected peak"
            );
            assert_eq!(
                peak_live_intermediates(&passes, &textures),
                brute_force_peak(&passes, &textures),
                "stable IDs must resolve through surviving pass order"
            );
        }
    }

    #[test]
    fn no_visible_effects_compile_to_legacy_scene() {
        let plan = compile_frame_execution_plan(
            &ResolvedEffectScene::default(),
            &EffectRegion::empty(),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &EffectRegistry::empty(),
        )
        .unwrap();
        assert!(matches!(plan, FrameExecutionPlan::LegacyScene));
    }

    #[test]
    fn compile_counts_only_visible_effect_instances() {
        let (mut scene, registry) = fused_local_stage_scene(3);
        scene.instances[1].region = EffectRegion::empty();
        let source_damage = EffectRegion::from_rect(EffectRect::new(0, 0, 200, 100).unwrap());
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &source_damage,
            EffectRect::new(0, 0, 200, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };

        assert_eq!(graph.stats.effect_instances, 2);
        assert_eq!(graph.instances.len(), 2);
    }

    #[test]
    fn builtin_background_material_has_stable_identity_and_canonical_pipeline() {
        let registry = EffectRegistry::with_builtin_background_blur();
        let id = builtin_background_blur_program_id();
        let program = &registry
            .get(id)
            .expect("builtin blur must be registered")
            .program;

        assert_eq!(BUILTIN_BACKGROUND_BLUR_NAME, "system.background_blur");
        assert_eq!(program.id, id);
        assert_eq!(program.nodes.len(), 4);
        assert!(matches!(
            program.nodes[0].kind,
            EffectNodeKind::Source(EffectSource::Backdrop)
        ));
        assert!(matches!(
            program.nodes[1].kind,
            EffectNodeKind::DualKawaseBlur(_)
        ));
        assert!(matches!(
            program.nodes[2].kind,
            EffectNodeKind::ColorMatrix(_)
        ));
        assert!(matches!(program.nodes[3].kind, EffectNodeKind::Noise(_)));
    }

    #[test]
    fn encoded_source_only_result_does_not_double_encode() {
        let source = EffectNodeId::new(1).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(19).unwrap(),
            nodes: vec![EffectNode::source(source, EffectSource::Backdrop)],
            output: source,
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(1).unwrap(),
                program: EffectProgramId::new(19).unwrap(),
                anchor: EffectAnchor::OutputPostProcess,
                target_bounds: region.bounding_rect().unwrap(),
                region: region.clone(),
                parameter_block: EffectParameterBlock::default(),
                coverage: None,
                signature: 1,
                frame_demand: EffectFrameDemand::OnDamage,
                visual_group: None,
                anchor_scope: EffectAnchorScope::VisualGroup,
                backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
            }],
        );
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible source effect must compile");
        };
        let final_pass = graph.passes.last().unwrap();
        assert!(!final_pass.encode_output);
        assert_eq!(final_pass.alpha_mode, EffectAlphaMode::Preserve);
        assert_eq!(final_pass.color_conversion, EffectColorConversion::None);
    }

    #[test]
    fn two_pass_blur_has_semantic_topology() {
        let (scene, registry) = blur_scene();
        let plan = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap();
        let FrameExecutionPlan::EffectGraph(graph) = plan else {
            panic!("visible effects must compile to an effect graph");
        };
        assert_eq!(
            graph
                .passes
                .iter()
                .map(|pass| pass.kind)
                .collect::<Vec<_>>(),
            vec![
                RenderPassKind::SceneCapture,
                RenderPassKind::DualKawaseDownsample,
                RenderPassKind::DualKawaseDownsample,
                RenderPassKind::DualKawaseUpsample,
                RenderPassKind::DualKawaseUpsample,
                RenderPassKind::Composite,
            ]
        );
    }

    #[test]
    fn intermediate_textures_expose_first_and_last_use() {
        let (scene, registry) = blur_scene();
        let plan = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap();
        let FrameExecutionPlan::EffectGraph(graph) = plan else {
            panic!("visible effects must compile to an effect graph");
        };
        assert!(
            graph
                .textures
                .iter()
                .filter(|texture| texture.source == GraphTextureSource::Intermediate)
                .all(|texture| texture.first_use.is_some() && texture.last_use.is_some())
        );
        assert!(graph.stats.peak_live_intermediates > 0);
    }

    #[test]
    fn dual_kawase_uses_decreasing_then_increasing_physical_levels() {
        let (scene, registry) = blur_scene();
        let plan = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap();
        let FrameExecutionPlan::EffectGraph(graph) = plan else {
            panic!("visible effects must compile to an effect graph");
        };
        let dimensions = graph
            .textures
            .iter()
            .filter(|texture| texture.source == GraphTextureSource::Intermediate)
            .map(|texture| (texture.width, texture.height))
            .collect::<Vec<_>>();
        assert_eq!(
            dimensions,
            vec![(248, 174), (124, 87), (248, 174), (496, 348)]
        );
        assert!(
            graph
                .passes
                .iter()
                .filter(|pass| matches!(
                    pass.kind,
                    RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
                ))
                .all(|pass| pass.blur_radius == Some(4.0))
        );
    }

    #[test]
    fn backdrop_capture_is_local_to_the_effect_dependency_domain() {
        let (scene, registry) = blur_scene();
        let instance = &scene.instances[0];
        let footprint = registry.get(instance.program).unwrap().aggregate_footprint;
        assert_eq!(footprint.sample_radius_x, 88);
        assert_eq!(footprint.sample_radius_y, 88);
        let plan = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap();
        let FrameExecutionPlan::EffectGraph(graph) = plan else {
            panic!("visible effects must compile to an effect graph");
        };
        let capture = graph
            .textures
            .iter()
            .find(|texture| texture.source == GraphTextureSource::CapturedScene)
            .unwrap();
        assert_eq!(
            capture.domain,
            expected_conservative_capture_domain(
                &registry,
                instance.program,
                &instance.region,
                EffectRect::new(0, 0, 1920, 1080).unwrap(),
            )
        );
    }

    #[test]
    fn stable_backdrop_blurs_the_output_once_whatever_the_window_size() {
        let output = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let composite_input = |width, height| {
            let region = EffectRegion::from_rect(EffectRect::new(100, 80, width, height).unwrap());
            let (mut scene, registry) = blur_scene_with_region(region.clone());
            scene.instances[0].stable_backdrop_signature = Some(42);
            let FrameExecutionPlan::EffectGraph(graph) =
                compile_frame_execution_plan(&scene, &region, output, &registry).unwrap()
            else {
                panic!("visible effects must compile to an effect graph");
            };
            let capture = graph
                .textures
                .iter()
                .find(|texture| texture.source == GraphTextureSource::CapturedScene)
                .unwrap();
            assert_eq!(capture.domain, output);
            assert_eq!(graph.instances[0].semantic_signature, 42);
            let composite = graph
                .passes
                .iter()
                .find(|pass| pass.kind == RenderPassKind::Composite)
                .unwrap();
            let mut input = graph
                .textures
                .iter()
                .find(|texture| composite.inputs.first() == Some(&texture.id))
                .unwrap()
                .clone();
            input.id = GraphTextureId::new(1).unwrap();
            input.first_use = None;
            input.last_use = None;
            input
        };
        assert_eq!(composite_input(320, 180), composite_input(400, 240));
    }

    #[test]
    fn ordinary_backdrop_keeps_the_instance_signature() {
        let (scene, registry) = blur_scene();
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &scene.instances[0].region,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };
        assert_eq!(graph.instances[0].semantic_signature, 7);
    }

    #[test]
    fn backdrop_sources_in_one_effect_instance_share_capture_semantics() {
        let first_source = EffectNodeId::new(1).unwrap();
        let second_source = EffectNodeId::new(2).unwrap();
        let blend = EffectNodeId::new(3).unwrap();
        let blur = EffectNodeId::new(4).unwrap();
        let program_id = EffectProgramId::new(2).unwrap();
        let program = EffectProgram {
            id: program_id,
            nodes: vec![
                EffectNode::source(first_source, EffectSource::Backdrop),
                EffectNode::source(second_source, EffectSource::Backdrop),
                EffectNode::blend(
                    blend,
                    vec![first_source, second_source],
                    BlendSpec::new(BlendMode::SourceOver, 1.0).unwrap(),
                ),
                EffectNode::dual_kawase(blur, blend, DualKawaseBlurSpec::new(4.0, 2, 1.0).unwrap()),
            ],
            output: blur,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Opaque,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        };
        let (scene, mut registry) = blur_scene();
        let prior_instance = scene.instances[0].clone();
        let region = prior_instance.region.clone();
        registry
            .insert(validate_effect_program(program).unwrap())
            .unwrap();

        let scene = ResolvedEffectScene::new(
            1,
            vec![prior_instance, test_instance(program_id, 2, region.clone())],
        );
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };
        let current_instance = EffectInstanceId::new(2).unwrap();
        let captures = graph
            .passes
            .iter()
            .filter(|pass| {
                pass.kind == RenderPassKind::SceneCapture && pass.instance == current_instance
            })
            .collect::<Vec<_>>();
        assert_eq!(captures.len(), 2);
        assert_eq!(captures[0].instance, captures[1].instance);
        assert_eq!(captures[0].checkpoint_dependencies.len(), 1);
        assert_eq!(
            captures[0].checkpoint_dependencies,
            captures[1].checkpoint_dependencies
        );

        let first_texture = graph
            .textures
            .iter()
            .find(|texture| Some(texture.id) == captures[0].output)
            .unwrap();
        let second_texture = graph
            .textures
            .iter()
            .find(|texture| Some(texture.id) == captures[1].output)
            .unwrap();
        assert_eq!(first_texture.source, GraphTextureSource::CapturedScene);
        assert_eq!(second_texture.source, GraphTextureSource::CapturedScene);
        assert_eq!(first_texture.domain, second_texture.domain);
        assert_eq!(
            (first_texture.width, first_texture.height),
            (second_texture.width, second_texture.height)
        );
        assert_eq!(first_texture.working_space, second_texture.working_space);
        assert_eq!(first_texture.origin, second_texture.origin);
    }

    #[test]
    fn overlapping_backdrop_stacks_expose_ordered_checkpoint_dependencies() {
        let (scene, registry) = blur_scene();
        let mut second = scene.instances[0].clone();
        second.id = EffectInstanceId::new(2).unwrap();
        second.signature = second.signature.saturating_add(1);
        let scene = ResolvedEffectScene::new(1, vec![scene.instances[0].clone(), second]);
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("overlapping effects must compile to an effect graph");
        };
        let captures = graph
            .passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
            .collect::<Vec<_>>();
        assert_eq!(captures.len(), 2);
        assert!(captures[0].checkpoint_dependencies.is_empty());
        assert_eq!(captures[1].checkpoint_dependencies.len(), 1);
        assert!(graph.passes.iter().any(|pass| {
            pass.kind == RenderPassKind::Composite
                && captures[1].checkpoint_dependencies.contains(&pass.id)
        }));
    }

    #[test]
    fn three_overlapping_backdrop_effects_expose_two_checkpoint_dependencies() {
        let (scene, registry) = blur_scene();
        let mut second = scene.instances[0].clone();
        second.id = EffectInstanceId::new(2).unwrap();
        second.signature = second.signature.saturating_add(1);
        let mut third = scene.instances[0].clone();
        third.id = EffectInstanceId::new(3).unwrap();
        third.signature = third.signature.saturating_add(2);
        let scene = ResolvedEffectScene::new(1, vec![scene.instances[0].clone(), second, third]);
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("overlapping effects must compile to an effect graph");
        };
        let captures = graph
            .passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
            .collect::<Vec<_>>();

        assert_eq!(captures.len(), 3);
        assert!(captures[0].checkpoint_dependencies.is_empty());
        assert_eq!(captures[1].checkpoint_dependencies.len(), 1);
        assert!(captures[2].checkpoint_dependencies.len() >= 2);
        assert!(
            captures[2]
                .checkpoint_dependencies
                .iter()
                .all(|dependency| {
                    graph.passes.iter().any(|pass| {
                        pass.id == *dependency && pass.kind == RenderPassKind::Composite
                    })
                })
        );
    }

    #[test]
    fn compiled_effect_instances_preserve_resolved_semantic_signatures() {
        let (mut scene, registry) = blur_scene();
        scene.instances[0].signature = 0xfeed_cafe;
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };

        assert_eq!(graph.instances[0].semantic_signature, 0xfeed_cafe);
    }

    #[test]
    fn continuous_lower_effect_demand_reaches_later_checkpoint_damage() {
        let (base, registry) = blur_scene();
        let mut lower = base.instances[0].clone();
        lower.frame_demand = EffectFrameDemand::Continuous;
        let mut upper = lower.clone();
        upper.id = EffectInstanceId::new(2).unwrap();
        upper.anchor = EffectAnchor::BeforeSurface(2);
        upper.scene_order = EffectSceneOrder::for_anchor(upper.anchor);
        upper.frame_demand = EffectFrameDemand::OnDamage;
        let scene = ResolvedEffectScene::new(2, vec![lower.clone(), upper]);
        let continuous_dirty = scene.frame_demand_snapshot().dirty_region;
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &continuous_dirty, output_bounds, &registry)
                .unwrap()
        else {
            panic!("continuous stacked backdrop effects must compile");
        };
        let upper_capture = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::SceneCapture
                    && pass.instance == EffectInstanceId::new(2).unwrap()
            })
            .expect("upper backdrop capture");
        let upper_domain = graph
            .textures
            .iter()
            .find(|texture| Some(texture.id) == upper_capture.output)
            .expect("upper capture texture")
            .domain;
        let checkpoint_update = graph.final_damage.intersect_rect(upper_domain);

        assert!(!upper_capture.checkpoint_dependencies.is_empty());
        assert!(!continuous_dirty.is_empty());
        assert!(
            !checkpoint_update.is_empty(),
            "continuous lower effect work must dirty pixels copied into the upper checkpoint"
        );
        assert!(
            graph
                .final_damage
                .contains_point(lower.target_bounds.x, lower.target_bounds.y),
            "frame-local continuous demand must remain in final damage"
        );
    }

    fn repeated_region(rect: EffectRect, count: usize) -> EffectRegion {
        let mut region = EffectRegion::empty();
        for _ in 0..count {
            region.push(rect);
        }
        region
    }

    fn region_area(region: &EffectRegion) -> u64 {
        region.rects().iter().fold(0_u64, |total, rect| {
            total.saturating_add(u64::from(rect.width) * u64::from(rect.height))
        })
    }

    fn translated_region(region: &EffectRegion, dx: i32, dy: i32) -> EffectRegion {
        let mut translated = EffectRegion::empty();
        for rect in region.rects() {
            translated.push(
                EffectRect::new(rect.x + dx, rect.y + dy, rect.width, rect.height)
                    .expect("translated test rectangle is valid"),
            );
        }
        translated
    }

    fn relative_rects(region: &EffectRegion, dx: i32, dy: i32) -> Vec<EffectRect> {
        region
            .rects()
            .iter()
            .map(|rect| {
                EffectRect::new(rect.x - dx, rect.y - dy, rect.width, rect.height)
                    .expect("relative test rectangle is valid")
            })
            .collect()
    }

    fn demand_test_instance(
        id: u64,
        output_influence_region: EffectRegion,
        capture_region: EffectRegion,
        dependencies: Vec<EffectInstanceId>,
    ) -> CompiledEffectInstance {
        CompiledEffectInstance {
            sample_radius: (0, 0),
            semantic_signature: 0,
            id: EffectInstanceId::new(id).unwrap(),
            frame_demand: EffectFrameDemand::OnDamage,
            output_influence_region,
            capture_region,
            dependencies,
        }
    }

    fn demand_test_graph(instances: Vec<CompiledEffectInstance>) -> CompiledFrameGraph {
        CompiledFrameGraph {
            passes: Vec::new(),
            textures: Vec::new(),
            instances,
            final_damage: EffectRegion::empty(),
            stats: RenderGraphCompileStats::default(),
        }
    }

    fn metadata_test_pass(
        instance: EffectInstanceId,
        inputs: Vec<GraphTextureId>,
        output: Option<GraphTextureId>,
    ) -> CompiledRenderPass {
        CompiledRenderPass {
            composite_opacity: None,
            id: GraphPassId::new(1).unwrap(),
            kind: RenderPassKind::SceneCapture,
            final_kawase_upsample: false,
            inputs,
            output,
            damage: EffectRegion::empty(),
            instance,
            anchor: EffectAnchor::OutputPostProcess,
            blur_radius: None,
            stage: None,
            fused_stages: Vec::new(),
            parameter_block: EffectParameterBlock::default(),
            coverage: None,
            alpha_mode: EffectAlphaMode::Opaque,
            encode_output: false,
            color_conversion: EffectColorConversion::None,
            checkpoint_dependencies: Vec::new(),
            visual_group: None,
            anchor_scope: EffectAnchorScope::VisualGroup,
            visible_clip_fallback: None,
            terminal_kawase: None,
        }
    }

    fn assert_metadata_issue(
        graph: &CompiledFrameGraph,
        expected_kind: &str,
        expected_instance: Option<u64>,
        expected_dependency: Option<u64>,
        expected_pass: Option<u16>,
        expected_texture: Option<u16>,
    ) {
        let issue = graph_execution_metadata_issue(graph).expect("fixture is incomplete");
        assert_eq!(issue.kind.as_str(), expected_kind);
        assert_eq!(
            issue.instance_id.map(EffectInstanceId::get),
            expected_instance
        );
        assert_eq!(
            issue.dependency_id.map(EffectInstanceId::get),
            expected_dependency
        );
        assert_eq!(issue.pass_id.map(GraphPassId::get), expected_pass);
        assert_eq!(issue.texture_id.map(GraphTextureId::get), expected_texture);
        assert_eq!(
            graph_execution_metadata_is_complete(graph),
            graph_execution_metadata_issue(graph).is_none()
        );
    }

    #[test]
    fn graph_execution_metadata_reports_first_duplicate_instance_id() {
        let duplicate = EffectInstanceId::new(1).unwrap();
        let graph = demand_test_graph(vec![
            demand_test_instance(1, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
            demand_test_instance(1, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
        ]);

        assert_metadata_issue(
            &graph,
            "instance_id_not_unique",
            Some(duplicate.get()),
            None,
            None,
            None,
        );
    }

    #[test]
    fn graph_execution_metadata_accepts_complete_fixture() {
        let graph = demand_test_graph(vec![demand_test_instance(
            1,
            EffectRegion::empty(),
            EffectRegion::empty(),
            Vec::new(),
        )]);

        let issue = graph_execution_metadata_issue(&graph);

        assert_eq!(issue, None);
        assert_eq!(
            graph_execution_metadata_is_complete(&graph),
            issue.is_none()
        );
    }

    #[test]
    fn graph_execution_metadata_reports_missing_or_non_unique_dependency() {
        let missing = demand_test_graph(vec![demand_test_instance(
            1,
            EffectRegion::empty(),
            EffectRegion::empty(),
            vec![EffectInstanceId::new(9).unwrap()],
        )]);
        assert_metadata_issue(
            &missing,
            "dependency_missing_or_not_unique",
            Some(1),
            Some(9),
            None,
            None,
        );

        let ambiguous = demand_test_graph(vec![
            demand_test_instance(
                1,
                EffectRegion::empty(),
                EffectRegion::empty(),
                vec![EffectInstanceId::new(7).unwrap()],
            ),
            demand_test_instance(7, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
            demand_test_instance(7, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
        ]);
        assert_metadata_issue(
            &ambiguous,
            "dependency_missing_or_not_unique",
            Some(1),
            Some(7),
            None,
            None,
        );
    }

    #[test]
    fn graph_execution_metadata_reports_dependency_that_is_not_earlier() {
        let graph = demand_test_graph(vec![
            demand_test_instance(
                1,
                EffectRegion::empty(),
                EffectRegion::empty(),
                vec![EffectInstanceId::new(2).unwrap()],
            ),
            demand_test_instance(2, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
        ]);
        assert_metadata_issue(
            &graph,
            "dependency_not_earlier",
            Some(1),
            Some(2),
            None,
            None,
        );
    }

    #[test]
    fn graph_execution_metadata_reports_missing_pass_instance() {
        let mut graph = demand_test_graph(vec![demand_test_instance(
            1,
            EffectRegion::empty(),
            EffectRegion::empty(),
            Vec::new(),
        )]);
        graph.passes.push(metadata_test_pass(
            EffectInstanceId::new(9).unwrap(),
            Vec::new(),
            None,
        ));
        assert_metadata_issue(
            &graph,
            "pass_instance_missing_or_not_unique",
            Some(9),
            None,
            Some(1),
            None,
        );
    }

    #[test]
    fn graph_execution_metadata_rejects_non_unique_pass_instance_during_preflight() {
        let repeated = EffectInstanceId::new(7).unwrap();
        let mut graph = demand_test_graph(vec![
            demand_test_instance(7, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
            demand_test_instance(7, EffectRegion::empty(), EffectRegion::empty(), Vec::new()),
        ]);
        graph
            .passes
            .push(metadata_test_pass(repeated, Vec::new(), None));

        let issue = graph_execution_metadata_issue(&graph).expect("duplicate id is invalid");

        assert_eq!(issue.kind.as_str(), "instance_id_not_unique");
        assert_eq!(issue.instance_id, Some(repeated));
        assert!(!graph_execution_metadata_is_complete(&graph));
    }

    #[test]
    fn graph_execution_metadata_reports_missing_pass_texture() {
        let mut graph = demand_test_graph(vec![demand_test_instance(
            1,
            EffectRegion::empty(),
            EffectRegion::empty(),
            Vec::new(),
        )]);
        graph.passes.push(metadata_test_pass(
            EffectInstanceId::new(1).unwrap(),
            vec![GraphTextureId::new(7).unwrap()],
            None,
        ));
        assert_metadata_issue(&graph, "pass_texture_missing", None, None, Some(1), Some(7));

        graph.passes[0].inputs.clear();
        graph.passes[0].output = Some(GraphTextureId::new(8).unwrap());
        assert_metadata_issue(&graph, "pass_texture_missing", None, None, Some(1), Some(8));
    }

    #[test]
    fn effect_demand_diagnostics_classify_explicit_caller_full() {
        let graph = demand_test_graph(Vec::new());
        let repair = EffectRegion::from_rect(EffectRect::new(1, 1, 1, 1).unwrap());

        let (demand, diagnostics) =
            plan_effect_execution_demand_with_diagnostics(&graph, &repair, true, false);

        assert!(demand.is_conservative_full());
        assert_eq!(diagnostics.cause.as_str(), "caller_conservative_full");
        assert_eq!(diagnostics.metadata_issue, None);
    }

    #[test]
    fn effect_demand_conservative_cause_names_are_stable() {
        assert_eq!(EffectDemandConservativeCause::None.as_str(), "none");
        assert_eq!(
            EffectDemandConservativeCause::CallerConservativeFull.as_str(),
            "caller_conservative_full"
        );
        assert_eq!(
            EffectDemandConservativeCause::RepairRegionUnrepresentable.as_str(),
            "repair_region_unrepresentable"
        );
        assert_eq!(
            EffectDemandConservativeCause::GraphMetadataIncomplete.as_str(),
            "graph_metadata_incomplete"
        );
        assert_eq!(
            EffectDemandConservativeCause::DependencyLookupFailed.as_str(),
            "dependency_lookup_failed"
        );
    }

    #[test]
    fn effect_demand_diagnostics_classify_unrepresentable_repair_region() {
        let graph = demand_test_graph(Vec::new());
        let mut repair = EffectRegion::empty();
        for y in 0..=MAX_EFFECT_REGION_RECTS {
            repair.push(EffectRect {
                x: 100,
                y: y as i32,
                width: u32::MAX,
                height: 1,
            });
        }
        assert!(!repair.is_empty());
        assert!(repair.bounding_rect().is_none());

        let (demand, diagnostics) =
            plan_effect_execution_demand_with_diagnostics(&graph, &repair, false, false);

        assert!(demand.is_conservative_full());
        assert_eq!(diagnostics.cause.as_str(), "repair_region_unrepresentable");
        assert_eq!(diagnostics.metadata_issue, None);
    }

    #[test]
    fn effect_demand_diagnostics_classify_metadata_preflight_before_dependency_lookup() {
        let graph = demand_test_graph(vec![demand_test_instance(
            1,
            EffectRegion::from_rect(EffectRect::new(0, 0, 5, 5).unwrap()),
            EffectRegion::from_rect(EffectRect::new(0, 0, 5, 5).unwrap()),
            vec![EffectInstanceId::new(99).unwrap()],
        )]);
        let repair = EffectRegion::from_rect(EffectRect::new(0, 0, 5, 5).unwrap());

        let (demand, diagnostics) =
            plan_effect_execution_demand_with_diagnostics(&graph, &repair, false, false);

        assert!(demand.is_conservative_full());
        assert_eq!(diagnostics.cause.as_str(), "graph_metadata_incomplete");
        let issue = diagnostics
            .metadata_issue
            .expect("preflight issue is captured");
        assert_eq!(issue.kind.as_str(), "dependency_missing_or_not_unique");
        assert_eq!(issue.instance_id.map(EffectInstanceId::get), Some(1));
        assert_eq!(issue.dependency_id.map(EffectInstanceId::get), Some(99));
        // Every dependency is checked by the same preflight before reverse traversal,
        // so the defensive lookup fallback cannot be reached for an immutable graph.
    }

    fn region_covers_region(container: &EffectRegion, required: &EffectRegion) -> bool {
        if required.is_empty() {
            return true;
        }
        if required.bounding_rect().is_none() {
            return false;
        }
        required.rects().iter().all(|rect| {
            let right = rect.right().saturating_sub(1);
            let bottom = rect.bottom().saturating_sub(1);
            [
                (rect.x, rect.y),
                (right, rect.y),
                (rect.x, bottom),
                (right, bottom),
            ]
            .into_iter()
            .all(|(x, y)| container.contains_point(x, y))
        })
    }

    fn region_is_subset_of(region: &EffectRegion, clip: &EffectRegion) -> bool {
        region.rects().iter().all(|rect| {
            (rect.y..rect.bottom())
                .all(|y| (rect.x..rect.right()).all(|x| clip.contains_point(x, y)))
        })
    }

    fn semantically_equal_regions(left: &EffectRegion, right: &EffectRegion) -> bool {
        left.subtract(right).is_empty() && right.subtract(left).is_empty()
    }

    #[test]
    fn fragmented_dependency_coverage_is_propagated_once() {
        let rect = EffectRect::new(20, 30, 100, 80).unwrap();
        let first_id = EffectInstanceId::new(1).unwrap();
        let second_id = EffectInstanceId::new(2).unwrap();
        let graph = demand_test_graph(vec![
            demand_test_instance(
                1,
                EffectRegion::from_rect(rect),
                EffectRegion::from_rect(rect),
                Vec::new(),
            ),
            demand_test_instance(
                2,
                EffectRegion::from_rect(rect),
                EffectRegion::from_rect(rect),
                vec![first_id],
            ),
        ]);
        let repair = repeated_region(rect, 71);

        let demand = plan_effect_execution_demand(&graph, &repair, false);

        assert!(demand.contains(first_id));
        assert!(demand.contains(second_id));
        assert_eq!(demand.plan_stats().dependency_edge_count, 1);
        assert_eq!(demand.plan_stats().dependency_propagations, 1);
        assert!(demand.plan_stats().max_instance_region_rect_count <= 128);
    }

    #[test]
    fn fragmented_visible_repair_falls_back_to_output_influence_without_bbox() {
        let instance = EffectInstanceId::new(1).unwrap();
        let mut output = EffectRegion::from_rect(EffectRect::new(0, 0, 200, 10).unwrap());
        output.push(EffectRect::new(300, 0, 200, 10).unwrap());
        let graph = demand_test_graph(vec![demand_test_instance(
            1,
            output.clone(),
            output.clone(),
            Vec::new(),
        )]);
        let mut repair = EffectRegion::empty();
        for index in 0..128 {
            repair.push(EffectRect::new(index, 0, 500 - index as u32, 10).unwrap());
        }

        let demand = plan_effect_execution_demand(&graph, &repair, false);

        assert_eq!(demand.output_region(instance), Some(&output));
        assert!(region_is_subset_of(
            demand.output_region(instance).unwrap(),
            &output
        ));
        assert!(
            !demand
                .output_region(instance)
                .unwrap()
                .contains_point(200, 0)
        );
        assert_eq!(demand.plan_stats().region_representation_overflows, 1);
        assert_eq!(demand.plan_stats().visible_clip_fallbacks, 1);
        assert_eq!(
            demand.visible_clip_fallbacks(),
            &[EffectVisibleClipFallback {
                instance,
                pass: None,
                input_rect_count: 128,
                clip_rect_count: 2,
            }]
        );
    }

    #[test]
    fn fragmented_backdrop_dependency_falls_back_within_dependency_output() {
        let lower = EffectInstanceId::new(1).unwrap();
        let mut lower_output = EffectRegion::from_rect(EffectRect::new(1000, 0, 200, 1).unwrap());
        lower_output.push(EffectRect::new(1400, 0, 100, 1).unwrap());
        let consumer_output = EffectRegion::from_rect(EffectRect::new(0, 0, 10, 1).unwrap());
        let mut consumer_capture = EffectRegion::empty();
        for index in 0..128 {
            consumer_capture.push(EffectRect::new(1000 + index, 0, 500 - index as u32, 1).unwrap());
        }
        let graph = demand_test_graph(vec![
            demand_test_instance(1, lower_output.clone(), lower_output.clone(), Vec::new()),
            demand_test_instance(2, consumer_output.clone(), consumer_capture, vec![lower]),
        ]);

        let demand = plan_effect_execution_demand(&graph, &consumer_output, false);

        assert_eq!(demand.output_region(lower), Some(&lower_output));
        assert!(region_is_subset_of(
            demand.output_region(lower).unwrap(),
            &lower_output
        ));
        assert!(!demand.output_region(lower).unwrap().contains_point(1200, 0));
        assert_eq!(demand.plan_stats().region_representation_overflows, 1);
        assert_eq!(demand.plan_stats().visible_clip_fallbacks, 1);
        assert_eq!(
            demand.visible_clip_fallbacks(),
            &[EffectVisibleClipFallback {
                instance: lower,
                pass: None,
                input_rect_count: 128,
                clip_rect_count: 2,
            }]
        );
    }

    #[test]
    fn fragmented_transitive_dependencies_propagate_in_reverse_order() {
        let first_id = EffectInstanceId::new(1).unwrap();
        let second_id = EffectInstanceId::new(2).unwrap();
        let third_id = EffectInstanceId::new(3).unwrap();
        let first_region = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let second_region = repeated_region(EffectRect::new(200, 0, 50, 100).unwrap(), 9);
        let third_region = EffectRegion::from_rect(EffectRect::new(400, 0, 50, 100).unwrap());
        let graph = demand_test_graph(vec![
            demand_test_instance(1, first_region.clone(), first_region.clone(), Vec::new()),
            demand_test_instance(2, second_region, first_region.clone(), vec![first_id]),
            demand_test_instance(
                3,
                third_region,
                EffectRegion::from_rect(EffectRect::new(200, 0, 50, 100).unwrap()),
                vec![second_id],
            ),
        ]);
        let repair = EffectRegion::from_rect(EffectRect::new(400, 0, 50, 100).unwrap());

        let demand = plan_effect_execution_demand(&graph, &repair, false);

        assert!(demand.contains(first_id));
        assert!(demand.contains(second_id));
        assert!(demand.contains(third_id));
        assert_eq!(demand.plan_stats().dependency_edge_count, 2);
        assert_eq!(demand.plan_stats().dependency_propagations, 2);
    }

    #[test]
    fn dependency_metadata_must_reference_earlier_instances() {
        let first_id = EffectInstanceId::new(1).unwrap();
        let second_id = EffectInstanceId::new(2).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(0, 0, 20, 20).unwrap());
        let mut graph = demand_test_graph(vec![
            demand_test_instance(1, region.clone(), region.clone(), Vec::new()),
            demand_test_instance(2, region.clone(), region, vec![first_id]),
        ]);
        assert!(graph_execution_metadata_is_complete(&graph));

        graph.instances[0].dependencies.push(second_id);

        assert!(!graph_execution_metadata_is_complete(&graph));
        let demand = plan_effect_execution_demand(
            &graph,
            &EffectRegion::from_rect(EffectRect::new(0, 0, 20, 20).unwrap()),
            false,
        );
        assert!(demand.is_conservative_full());
    }

    #[test]
    fn moving_visual_group_backdrop_demand_is_bounded_across_fragmented_repairs() {
        let output_bounds = EffectRect::new(0, 0, 256, 192).unwrap();
        let source_damage = EffectRegion::from_rect(output_bounds);
        let (base_scene, registry) = blur_scene();
        let base_instance = base_scene.instances[0].clone();
        let translations = [-16, -8, 0, 1, 32, 80, 128, 80, 1, -8, -16];
        let mut graph_shape = None;

        for translation in translations.into_iter().cycle().take(256) {
            let instances = [0_u32, 1, 2, 3]
                .into_iter()
                .map(|index| {
                    let mut instance = base_instance.clone();
                    let x = 16 + translation + i32::try_from(index).unwrap() * 24;
                    let region = EffectRegion::from_rect(EffectRect::new(x, 48, 64, 80).unwrap());
                    instance.id = EffectInstanceId::new(u64::from(index + 1)).unwrap();
                    instance.anchor = EffectAnchor::BeforeSurface(100 + index);
                    instance.anchor_scope = EffectAnchorScope::VisualGroup;
                    instance.visual_group = Some(VisualGroupId::new(index + 1).unwrap());
                    instance.scene_order = EffectSceneOrder::for_anchor(instance.anchor);
                    instance.target_bounds = region.bounding_rect().unwrap();
                    instance.region = region;
                    instance.signature = u64::from(index + 1);
                    instance
                })
                .collect();
            let scene = ResolvedEffectScene::new(1, instances);
            let FrameExecutionPlan::EffectGraph(graph) =
                compile_frame_execution_plan(&scene, &source_damage, output_bounds, &registry)
                    .unwrap()
            else {
                panic!("moving visual-group backdrop topology must compile");
            };

            assert_eq!(graph.instances.len(), 4);
            assert!(
                graph.passes.iter().all(|pass| {
                    pass.anchor_scope == EffectAnchorScope::VisualGroup
                        && (!matches!(
                            pass.kind,
                            RenderPassKind::SceneCapture | RenderPassKind::Composite
                        ) || pass.visual_group.is_some())
                }),
                "unexpected pass topology"
            );
            assert!(graph.instances.iter().enumerate().all(|(index, instance)| {
                instance.dependencies.iter().all(|dependency_id| {
                    unique_instance_index(&graph, *dependency_id)
                        .is_some_and(|dependency_index| dependency_index < index)
                })
            }));

            let moving_region = graph
                .instances
                .last()
                .expect("fourth visual-group instance")
                .output_influence_region
                .clone();
            let fragmented_repair = moving_region
                .rects()
                .first()
                .copied()
                .map_or_else(EffectRegion::empty, |rect| repeated_region(rect, 71));
            let equivalent_repair = moving_region.clone();
            let fragmented_demand = plan_effect_execution_demand(&graph, &fragmented_repair, false);
            let equivalent_demand = plan_effect_execution_demand(&graph, &equivalent_repair, false);
            let edge_count = graph
                .instances
                .iter()
                .map(|instance| instance.dependencies.len())
                .sum::<usize>();
            assert!(
                edge_count > 0,
                "overlapping backdrop topology lost dependencies"
            );
            assert!(
                graph
                    .passes
                    .iter()
                    .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
                    .any(|pass| !pass.checkpoint_dependencies.is_empty())
            );
            let shape = (graph.passes.len(), graph.textures.len());
            if let Some(first_shape) = graph_shape {
                assert_eq!(first_shape, shape, "translation changed graph topology");
            } else {
                graph_shape = Some(shape);
            }

            assert!(!fragmented_demand.is_conservative_full());
            assert_eq!(
                fragmented_demand
                    .instances
                    .iter()
                    .map(|instance| instance.id)
                    .collect::<Vec<_>>(),
                equivalent_demand
                    .instances
                    .iter()
                    .map(|instance| instance.id)
                    .collect::<Vec<_>>(),
                "repair representation changed selected identities at translation {translation}"
            );
            assert!(semantically_equal_regions(
                &fragmented_demand.execution_region,
                &equivalent_demand.execution_region
            ));
            assert!(
                fragmented_demand.plan_stats().dependency_propagations <= edge_count,
                "dependency edge propagated more than once at translation {translation}"
            );
            assert!(
                fragmented_demand
                    .plan_stats()
                    .max_instance_region_rect_count
                    <= MAX_EFFECT_REGION_RECTS
            );
            assert!(
                fragmented_demand
                    .instances
                    .iter()
                    .all(|instance| !instance.output_region.is_empty())
            );
            for (consumer_index, consumer) in graph.instances.iter().enumerate() {
                let Some(consumer_demand) = fragmented_demand.output_region(consumer.id) else {
                    continue;
                };
                assert!(region_covers_region(
                    &fragmented_demand.execution_region,
                    consumer_demand
                ));
                if !consumer.dependencies.is_empty() {
                    assert!(region_covers_region(
                        &fragmented_demand.execution_region,
                        &consumer.capture_region
                    ));
                }
                for dependency_id in &consumer.dependencies {
                    let dependency_index = unique_instance_index(&graph, *dependency_id)
                        .expect("validated dependency index");
                    let required = consumer.capture_region.intersect_bounded_within(
                        &graph.instances[dependency_index].output_influence_region,
                    );
                    if !required.is_empty() {
                        let dependency_demand = fragmented_demand
                            .output_region(*dependency_id)
                            .expect("required dependency must be selected");
                        assert!(region_covers_region(dependency_demand, &required));
                    }
                }
                assert!(
                    consumer_demand.rects().len() <= MAX_EFFECT_REGION_RECTS,
                    "selected output region exceeded representation bound at instance {consumer_index}"
                );
            }
        }
    }

    #[test]
    fn target_content_only_effects_skip_backdrop_checkpoint_scans() {
        let registry = target_content_registry();
        let program = EffectProgramId::new(14).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![
                test_instance(program, 1, region.clone()),
                test_instance(program, 2, region),
            ],
        );
        reset_peak_live_work_counters();

        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("target-content effects must compile to an effect graph");
        };

        assert_eq!(checkpoint_intersection_checks(), 0);
        assert!(
            graph
                .instances
                .iter()
                .all(|instance| instance.dependencies.is_empty())
        );
        assert!(
            graph
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::SurfaceCapture)
                .all(|pass| pass.checkpoint_dependencies.is_empty())
        );
    }

    #[test]
    fn backdrop_dependency_collection_scans_each_checkpoint_once() {
        let (scene, registry) = blur_scene();
        let base = scene.instances[0].clone();
        let instances = (1..=3)
            .map(|id| {
                let mut instance = base.clone();
                instance.id = EffectInstanceId::new(id).unwrap();
                instance.signature = id;
                instance
            })
            .collect();
        let scene = ResolvedEffectScene::new(1, instances);
        reset_peak_live_work_counters();

        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("backdrop effects must compile to an effect graph");
        };

        assert_eq!(checkpoint_intersection_checks(), 3);
        assert!(graph.instances[0].dependencies.is_empty());
        assert_eq!(
            graph.instances[1].dependencies,
            vec![EffectInstanceId::new(1).unwrap()]
        );
        assert_eq!(
            graph.instances[2].dependencies,
            vec![
                EffectInstanceId::new(1).unwrap(),
                EffectInstanceId::new(2).unwrap()
            ]
        );
    }

    #[test]
    fn non_intersecting_backdrop_checkpoints_remain_excluded() {
        let (scene, registry) = separated_blur_scene();
        reset_peak_live_work_counters();

        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("separated backdrop effects must compile to an effect graph");
        };

        assert_eq!(checkpoint_intersection_checks(), 1);
        assert!(
            graph
                .instances
                .iter()
                .all(|instance| instance.dependencies.is_empty())
        );
        assert!(
            graph
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
                .all(|pass| pass.checkpoint_dependencies.is_empty())
        );
    }

    #[test]
    fn higher_public_child_effect_depends_on_lower_effect_and_its_content() {
        let (base_scene, registry) = blur_scene();
        let program = base_scene.instances[0].program;
        let group = VisualGroupId::new(9).unwrap();
        let child = |id, surface_id, surface_order| {
            let region = EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap());
            ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(id).unwrap(),
                program,
                anchor: EffectAnchor::BeforeSurface(surface_id),
                target_bounds: region.bounding_rect().unwrap(),
                region,
                parameter_block: EffectParameterBlock::default(),
                coverage: None,
                signature: id,
                frame_demand: EffectFrameDemand::OnDamage,
                visual_group: Some(group),
                anchor_scope: EffectAnchorScope::Surface,
                backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                scene_order: EffectSceneOrder {
                    group_order: group.get(),
                    surface_order,
                    phase: 0,
                },
            }
        };
        let lower = child(20, 20, 0);
        let higher = child(1, 10, 1);
        let scene = ResolvedEffectScene::new(1, vec![higher.clone(), lower.clone()]);
        assert_eq!(
            scene
                .instances
                .iter()
                .map(|instance| instance.id)
                .collect::<Vec<_>>(),
            vec![lower.id, higher.id]
        );

        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("overlapping public child effects must compile to an effect graph");
        };
        let captures = graph
            .passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
            .collect::<Vec<_>>();
        assert_eq!(captures.len(), 2);
        assert_eq!(captures[0].instance, lower.id);
        assert_eq!(captures[1].instance, higher.id);
        assert_eq!(captures[0].checkpoint_dependencies, Vec::new());
        assert_eq!(captures[1].checkpoint_dependencies.len(), 1);
        assert!(graph.passes.iter().any(|pass| {
            pass.kind == RenderPassKind::Composite
                && captures[1].checkpoint_dependencies.contains(&pass.id)
                && pass.instance == lower.id
        }));
        let higher_capture_texture = graph
            .textures
            .iter()
            .find(|texture| {
                texture.source == GraphTextureSource::CapturedScene
                    && graph.passes.iter().any(|pass| {
                        pass.instance == higher.id
                            && pass.kind == RenderPassKind::SceneCapture
                            && pass.output == Some(texture.id)
                    })
            })
            .expect("higher child must capture its resolved backdrop");
        assert_eq!(
            higher_capture_texture.domain,
            expected_conservative_capture_domain(
                &registry,
                higher.program,
                &higher.region,
                EffectRect::new(0, 0, 1920, 1080).unwrap(),
            )
        );
    }

    #[test]
    fn graph_explanation_is_deterministic_and_source_free() {
        let (scene, registry) = blur_scene();
        let plan = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap();
        let FrameExecutionPlan::EffectGraph(graph) = plan else {
            panic!("visible effects must compile to an effect graph");
        };
        let explanation = graph.explain();
        assert_eq!(explanation, graph.explain());
        let capture = graph
            .textures
            .iter()
            .find(|texture| texture.source == GraphTextureSource::CapturedScene)
            .expect("compiled graph has a captured-scene texture");
        let capture_pixels = u64::from(capture.width).saturating_mul(u64::from(capture.height));
        let output_pixels = region_pixels(&graph.instances[0].output_influence_region);
        assert!(explanation.starts_with(&format!(
            "effects graph: instances=1 passes=6 textures=6 peak_live=2 capture_px={capture_pixels} output_px={output_pixels}\n"
        )));
        assert!(explanation.contains("capture_scene"));
        assert!(explanation.contains("kawase_down"));
        assert!(!explanation.contains("#version"));
    }

    #[test]
    fn sparse_node_ids_compile_with_dense_lowering_storage() {
        let source = EffectNodeId::new(1).unwrap();
        let tint = EffectNodeId::new(30_000).unwrap();
        let noise = EffectNodeId::new(u16::MAX).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(15).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::TargetContent),
                EffectNode::tint(tint, source, TintSpec::WHITE),
                EffectNode::noise(noise, tint, NoiseSpec::new(NoiseKind::Hash, 0.1).unwrap()),
            ],
            output: noise,
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        assert_eq!(program.lowering.steps.len(), 3);
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![test_instance(
                EffectProgramId::new(15).unwrap(),
                1,
                region.clone(),
            )],
        );

        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("sparse node ids must compile to an effect graph");
        };

        assert_eq!(graph.stats.effect_instances, 1);
        assert_eq!(graph.stats.passes, 3);
        assert_eq!(graph.stats.textures, 4);
    }

    #[test]
    fn declaration_order_does_not_change_compiled_graph_semantics() {
        let backdrop = EffectNodeId::new(1).unwrap();
        let target = EffectNodeId::new(2).unwrap();
        let blend = EffectNodeId::new(3).unwrap();
        let make_program = |nodes| {
            validate_effect_program(EffectProgram {
                id: EffectProgramId::new(16).unwrap(),
                nodes,
                output: blend,
                working_space: EffectWorkingSpace::LinearSrgb,
                alpha_mode: EffectAlphaMode::Preserve,
                outsets: EffectOutsets::ZERO,
                frame_demand: EffectFrameDemand::OnDamage,
                failure_policy: EffectFailurePolicy::Passthrough,
            })
            .unwrap()
        };
        let first = make_program(vec![
            EffectNode::source(backdrop, EffectSource::Backdrop),
            EffectNode::source(target, EffectSource::TargetContent),
            EffectNode::blend(
                blend,
                vec![backdrop, target],
                BlendSpec::new(BlendMode::SourceOver, 1.0).unwrap(),
            ),
        ]);
        let second = make_program(vec![
            EffectNode::blend(
                blend,
                vec![backdrop, target],
                BlendSpec::new(BlendMode::SourceOver, 1.0).unwrap(),
            ),
            EffectNode::source(target, EffectSource::TargetContent),
            EffectNode::source(backdrop, EffectSource::Backdrop),
        ]);
        assert_eq!(first.topological_order, second.topological_order);
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![test_instance(
                EffectProgramId::new(16).unwrap(),
                1,
                region.clone(),
            )],
        );
        let compile = |program| {
            let mut registry = EffectRegistry::empty();
            registry.insert(program).unwrap();
            let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
                &scene,
                &region,
                EffectRect::new(0, 0, 100, 100).unwrap(),
                &registry,
            )
            .unwrap() else {
                panic!("equivalent programs must compile to an effect graph");
            };
            graph
        };

        assert_eq!(compile(first), compile(second));
    }

    #[test]
    fn selected_output_can_precede_an_unrelated_compiled_node() {
        let source = EffectNodeId::new(1).unwrap();
        let output = EffectNodeId::new(2).unwrap();
        let unrelated = EffectNodeId::new(3).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(17).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::TargetContent),
                EffectNode::tint(output, source, TintSpec::WHITE),
                EffectNode::source(unrelated, EffectSource::TargetContent),
            ],
            output,
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        assert_eq!(program.lowering.output_slot, 1);
        assert_eq!(program.lowering.steps.len(), 3);
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![test_instance(
                EffectProgramId::new(17).unwrap(),
                1,
                region.clone(),
            )],
        );

        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("unrelated valid nodes must remain compiled");
        };
        let tint_output = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::Fragment
                    && matches!(pass.stage, Some(EffectNodeKind::Tint(_)))
            })
            .and_then(|pass| pass.output)
            .expect("selected output stage must be compiled");
        let final_pass = graph.passes.last().expect("final composite pass");
        assert_eq!(final_pass.inputs, vec![tint_output]);
        assert_eq!(
            graph
                .passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::SurfaceCapture)
                .count(),
            2
        );
        assert_eq!(graph.stats.passes, 4);
    }

    #[test]
    fn built_in_local_nodes_compile_to_real_stage_passes() {
        let source = EffectNodeId::new(1).unwrap();
        let tint = EffectNodeId::new(2).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(9).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::Backdrop),
                EffectNode::tint(tint, source, TintSpec::WHITE),
            ],
            output: tint,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Opaque,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(1).unwrap(),
                program: EffectProgramId::new(9).unwrap(),
                anchor: EffectAnchor::OutputPostProcess,
                target_bounds: region.bounding_rect().unwrap(),
                region: region.clone(),
                parameter_block: EffectParameterBlock::default(),
                coverage: None,
                signature: 1,
                frame_demand: EffectFrameDemand::OnDamage,
                visual_group: None,
                anchor_scope: EffectAnchorScope::VisualGroup,
                backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
            }],
        );
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible local stage must compile to an effect graph");
        };
        assert_eq!(
            graph.passes.last().unwrap().color_conversion,
            EffectColorConversion::EncodeLinearToSrgb
        );
        assert!(graph.passes.iter().any(|pass| {
            pass.kind == RenderPassKind::Fragment
                && matches!(pass.stage, Some(EffectNodeKind::Tint(_)))
        }));
    }

    #[test]
    fn multi_input_stages_normalize_each_input_to_the_validated_working_space() {
        let backdrop = EffectNodeId::new(1).unwrap();
        let target = EffectNodeId::new(2).unwrap();
        let blend = EffectNodeId::new(3).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(11).unwrap(),
            nodes: vec![
                EffectNode::source(backdrop, EffectSource::Backdrop),
                EffectNode::source(target, EffectSource::TargetContent),
                EffectNode::blend(
                    blend,
                    vec![backdrop, target],
                    BlendSpec::new(BlendMode::SourceOver, 1.0).unwrap(),
                ),
            ],
            output: blend,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(1).unwrap(),
                program: EffectProgramId::new(11).unwrap(),
                anchor: EffectAnchor::OutputPostProcess,
                target_bounds: region.bounding_rect().unwrap(),
                region: region.clone(),
                parameter_block: EffectParameterBlock::default(),
                coverage: None,
                signature: 1,
                frame_demand: EffectFrameDemand::OnDamage,
                visual_group: None,
                anchor_scope: EffectAnchorScope::VisualGroup,
                backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
            }],
        );
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("multi-input effect must compile");
        };
        let normalize = graph
            .passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::NormalizeInput)
            .collect::<Vec<_>>();
        assert_eq!(normalize.len(), 2);
        let source_outputs = graph
            .passes
            .iter()
            .filter(|pass| {
                matches!(
                    pass.kind,
                    RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
                )
            })
            .map(|pass| pass.output.unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            normalize
                .iter()
                .map(|pass| pass.inputs[0])
                .collect::<Vec<_>>(),
            source_outputs
        );
        assert!(
            normalize
                .iter()
                .all(|pass| { pass.color_conversion == EffectColorConversion::DecodeSrgbToLinear })
        );
        let blend_pass = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Blend)
            .unwrap();
        assert_eq!(blend_pass.color_conversion, EffectColorConversion::None);
        assert_eq!(blend_pass.inputs.len(), 2);
        assert_eq!(
            blend_pass.inputs,
            normalize
                .iter()
                .map(|pass| pass.output.unwrap())
                .collect::<Vec<_>>()
        );
        assert!(blend_pass.inputs.iter().all(|input| {
            graph
                .textures
                .iter()
                .find(|texture| texture.id == *input)
                .is_some_and(|texture| texture.working_space == EffectWorkingSpace::LinearSrgb)
        }));
        let demand = plan_effect_execution_demand(&graph, &region, false);
        assert!(blend_pass.inputs.iter().all(|input| {
            graph
                .passes
                .iter()
                .filter(|pass| pass.output == Some(*input))
                .all(|pass| {
                    demand
                        .pass_output_region(pass.id)
                        .is_some_and(|required| !required.is_empty())
                })
        }));
        assert!(demand.plan_stats().pass_dependency_propagations >= 3);
    }

    #[test]
    fn mask_demand_propagates_to_its_content_input() {
        let source = EffectNodeId::new(1).unwrap();
        let mask = EffectNodeId::new(2).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(20).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::Backdrop),
                EffectNode::mask(
                    mask,
                    source,
                    MaskSpec {
                        mode: MaskMode::Alpha,
                    },
                ),
            ],
            output: mask,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(20, 30, 40, 25).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![test_instance(
                EffectProgramId::new(20).unwrap(),
                1,
                region.clone(),
            )],
        );
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("mask effect must compile to an effect graph");
        };
        let demand = plan_effect_execution_demand(&graph, &region, false);
        let mask_pass = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Mask)
            .expect("mask pass");
        let input = mask_pass.inputs[0];
        let producer = graph
            .passes
            .iter()
            .find(|pass| pass.output == Some(input))
            .expect("mask content producer");
        assert!(
            !demand
                .pass_output_region(producer.id)
                .expect("content demand")
                .is_empty()
        );
    }

    #[test]
    fn normalize_input_uses_non_zero_domains_and_consuming_footprint_damage() {
        let backdrop = EffectNodeId::new(1).unwrap();
        let target = EffectNodeId::new(2).unwrap();
        let custom = EffectNodeId::new(3).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(12).unwrap(),
            nodes: vec![
                EffectNode::source(backdrop, EffectSource::Backdrop),
                EffectNode::source(target, EffectSource::TargetContent),
                EffectNode::custom_fragment(
                    custom,
                    backdrop,
                    CustomFragmentSpec {
                        shader: ShaderModuleId::new(12).unwrap(),
                        declared_footprint: EffectFootprint::symmetric(4),
                        uniforms: Vec::new(),
                        auxiliary_inputs: vec![target],
                    },
                )
                .unwrap(),
            ],
            output: custom,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(500, 200, 30, 20).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(1).unwrap(),
                program: EffectProgramId::new(12).unwrap(),
                anchor: EffectAnchor::OutputPostProcess,
                target_bounds: region.bounding_rect().unwrap(),
                region: region.clone(),
                parameter_block: EffectParameterBlock::default(),
                coverage: None,
                signature: 1,
                frame_demand: EffectFrameDemand::OnDamage,
                visual_group: None,
                anchor_scope: EffectAnchorScope::VisualGroup,
                backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
            }],
        );
        let source_damage = EffectRegion::from_rect(EffectRect::new(512, 212, 2, 2).unwrap());
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &source_damage,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("multi-input custom effect must compile");
        };
        let normalize = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::NormalizeInput)
            .expect("auxiliary input requires normalization");
        let normalized_domain = graph
            .textures
            .iter()
            .find(|texture| texture.id == normalize.output.unwrap())
            .unwrap()
            .domain;
        assert_eq!(normalized_domain.x, 496);
        assert_eq!(normalized_domain.y, 196);
        assert!(normalize.damage.contains_point(504, 204));
        assert!(normalize.damage.contains_point(521, 221));
        assert!(!normalize.damage.contains_point(496, 196));
        assert!(
            normalize
                .damage
                .rects()
                .iter()
                .all(|rect| rect.intersect(normalized_domain).is_some())
        );
    }

    #[test]
    fn custom_fragment_preserves_primary_and_auxiliary_input_order() {
        let primary = EffectNodeId::new(1).unwrap();
        let auxiliary_a = EffectNodeId::new(2).unwrap();
        let auxiliary_b = EffectNodeId::new(3).unwrap();
        let custom = EffectNodeId::new(4).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(18).unwrap(),
            nodes: vec![
                EffectNode::source(primary, EffectSource::Backdrop),
                EffectNode::source(auxiliary_a, EffectSource::TargetContent),
                EffectNode::source(auxiliary_b, EffectSource::TargetContent),
                EffectNode::custom_fragment(
                    custom,
                    primary,
                    CustomFragmentSpec {
                        shader: ShaderModuleId::new(18).unwrap(),
                        declared_footprint: EffectFootprint::ZERO,
                        uniforms: Vec::new(),
                        auxiliary_inputs: vec![auxiliary_a, auxiliary_b],
                    },
                )
                .unwrap(),
            ],
            output: custom,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        assert_eq!(
            program.lowering.steps.last().unwrap().input_slots,
            vec![0, 1, 2]
        );
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![test_instance(
                EffectProgramId::new(18).unwrap(),
                1,
                region.clone(),
            )],
        );

        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("custom fragment must compile to an effect graph");
        };
        let source_outputs = graph
            .passes
            .iter()
            .filter(|pass| {
                matches!(
                    pass.kind,
                    RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
                )
            })
            .map(|pass| pass.output.unwrap())
            .collect::<Vec<_>>();
        let normalize = graph
            .passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::NormalizeInput)
            .collect::<Vec<_>>();
        let custom_pass = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::Fragment
                    && matches!(pass.stage, Some(EffectNodeKind::CustomFragment(_)))
            })
            .expect("custom fragment stage pass");
        assert_eq!(
            normalize
                .iter()
                .map(|pass| pass.inputs[0])
                .collect::<Vec<_>>(),
            source_outputs
        );
        assert_eq!(
            custom_pass.inputs,
            normalize
                .iter()
                .map(|pass| pass.output.unwrap())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn compatible_zero_footprint_local_stages_fuse_in_canonical_order() {
        let source = EffectNodeId::new(1).unwrap();
        let matrix = EffectNodeId::new(2).unwrap();
        let tint = EffectNodeId::new(3).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(10).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::Backdrop),
                EffectNode::color_matrix(
                    matrix,
                    source,
                    ColorMatrixSpec {
                        matrix: [
                            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
                            0.0, 1.0,
                        ],
                        bias: [0.0; 4],
                    },
                )
                .unwrap(),
                EffectNode::tint(
                    tint,
                    matrix,
                    TintSpec::new([1.0, 0.9, 0.8, 1.0], 0.5).unwrap(),
                ),
            ],
            output: tint,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Opaque,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(1).unwrap(),
                program: EffectProgramId::new(10).unwrap(),
                anchor: EffectAnchor::OutputPostProcess,
                target_bounds: region.bounding_rect().unwrap(),
                region: region.clone(),
                parameter_block: EffectParameterBlock::default(),
                coverage: None,
                signature: 1,
                frame_demand: EffectFrameDemand::OnDamage,
                visual_group: None,
                anchor_scope: EffectAnchorScope::VisualGroup,
                backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
            }],
        );
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible local stages must compile to an effect graph");
        };
        let stages = graph
            .passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::Fragment)
            .collect::<Vec<_>>();
        assert_eq!(stages.len(), 1);
        assert_eq!(stages[0].fused_stages.len(), 1);
        assert!(matches!(
            stages[0].stage,
            Some(EffectNodeKind::ColorMatrix(_))
        ));
        assert_eq!(
            graph.stats.peak_live_intermediates,
            brute_force_peak(&graph.passes, &graph.textures)
        );
    }

    #[test]
    fn compiled_mid_graph_fusion_preserves_surviving_pass_order_for_peak_live() {
        let (scene, registry) = fused_local_stage_scene(1);
        let region = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("fused local stage scene must compile to an effect graph");
        };
        let pass_ids = graph
            .passes
            .iter()
            .map(|pass| pass.id.get())
            .collect::<Vec<_>>();
        assert!(pass_ids.windows(2).any(|pair| pair[1] > pair[0] + 1));
        assert!(
            graph
                .passes
                .iter()
                .any(|pass| !pass.fused_stages.is_empty())
        );
        assert_eq!(
            graph.stats.peak_live_intermediates,
            brute_force_peak(&graph.passes, &graph.textures)
        );
    }

    #[test]
    fn compiled_multiple_fusions_keep_peak_live_exact_for_late_ids() {
        let (scene, registry) = fused_local_stage_scene(3);
        let region = EffectRegion::from_rect(EffectRect::new(0, 0, 200, 100).unwrap());
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 200, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("multiple fused local stage scene must compile to an effect graph");
        };
        let pass_ids = graph
            .passes
            .iter()
            .map(|pass| pass.id.get())
            .collect::<Vec<_>>();
        let gap_count = pass_ids
            .windows(2)
            .filter(|pair| pair[1] > pair[0] + 1)
            .count();
        assert!(gap_count >= 2, "expected multiple fusion-created ID gaps");
        assert!(graph.textures.iter().any(|texture| {
            texture.source == GraphTextureSource::Intermediate
                && texture
                    .first_use
                    .is_some_and(|first| usize::from(first.get()) > graph.passes.len())
        }));
        assert_eq!(
            graph.stats.peak_live_intermediates,
            brute_force_peak(&graph.passes, &graph.textures)
        );
    }

    #[test]
    fn peak_live_work_scales_with_intervals_and_passes() {
        let passes = (1..=256).map(test_pass).collect::<Vec<_>>();
        let textures = (1..=512)
            .map(|id| lifetime_texture(id, Some(1), Some(256), GraphTextureSource::Intermediate))
            .collect::<Vec<_>>();
        reset_peak_live_work_counters();

        assert_eq!(peak_live_intermediates(&passes, &textures), 512);
        assert_eq!(
            peak_live_work_counters(),
            PeakLiveWorkCounters {
                pass_position_map_entries: 256,
                interval_insertions: 512,
                sweep_steps: 256,
                graph_compiles: 0,
                instance_compiles: 0,
                node_visits: 0,
                program_lookup_map_builds: 0,
                output_map_builds: 0,
            }
        );
    }

    #[test]
    fn c2_effect_workloads_remove_repeated_instance_metadata() {
        let (single_scene, registry) = blur_scene();
        reset_peak_live_work_counters();
        let single_plan = compile_frame_execution_plan(
            &single_scene,
            &EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap();
        let single_counters = peak_live_work_counters();

        let base_instance = single_scene.instances[0].clone();
        let single_stats = match &single_plan {
            FrameExecutionPlan::EffectGraph(graph) => graph.stats,
            FrameExecutionPlan::LegacyScene => panic!("single effect must compile to a graph"),
        };
        println!("C2 effect one={single_counters:?} stats={single_stats:?}");
        assert_eq!(single_counters.graph_compiles, 1);
        assert_eq!(single_counters.instance_compiles, 1);
        assert_eq!(single_counters.program_lookup_map_builds, 0);
        assert_eq!(single_counters.output_map_builds, 0);

        for effect_count in [8_usize, 32] {
            let many_instances = (0..effect_count)
                .map(|index| {
                    let mut instance = base_instance.clone();
                    let id = u64::try_from(index + 1).expect("test effect id fits");
                    let region = EffectRegion::from_rect(
                        EffectRect::new(100 + (index as i32) * 40, 80, 160, 120)
                            .expect("test effect region"),
                    );
                    instance.id = EffectInstanceId::new(id).expect("test effect id is non-zero");
                    instance.region = region.clone();
                    instance.target_bounds = region.bounding_rect().expect("test effect bounds");
                    instance.signature = id;
                    instance
                })
                .collect::<Vec<_>>();
            let many_scene = ResolvedEffectScene::new(single_scene.generation, many_instances);
            reset_peak_live_work_counters();
            let many_plan = compile_frame_execution_plan(
                &many_scene,
                &EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap()),
                EffectRect::new(0, 0, 1920, 1080).unwrap(),
                &registry,
            )
            .unwrap();
            let many_counters = peak_live_work_counters();
            let many_stats = match &many_plan {
                FrameExecutionPlan::EffectGraph(graph) => graph.stats,
                FrameExecutionPlan::LegacyScene => panic!("many effects must compile to a graph"),
            };
            println!(
                "C2 effect count={effect_count} counters={many_counters:?} stats={many_stats:?}"
            );
            assert_eq!(many_counters.graph_compiles, 1);
            assert_eq!(many_counters.instance_compiles, effect_count);
            assert_eq!(many_counters.program_lookup_map_builds, 0);
            assert_eq!(many_counters.output_map_builds, 0);
            assert_eq!(
                many_counters.node_visits,
                effect_count * single_counters.node_visits
            );
            assert!(many_counters.node_visits > single_counters.node_visits);
        }
    }

    #[test]
    fn c2_uniform_only_parameter_changes_repeat_graph_work_without_topology_change() {
        let (scene, registry) = blur_scene();
        let mut changed_instance = scene.instances[0].clone();
        changed_instance
            .parameter_block
            .insert(
                EffectParameterId::new(1).expect("test parameter id"),
                EffectUniformValue::Float(0.75),
            )
            .expect("test uniform value");
        changed_instance.signature = changed_instance.signature.wrapping_add(1);
        let changed_scene = ResolvedEffectScene::new(scene.generation, vec![changed_instance]);
        let source_damage = EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap());
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();

        reset_peak_live_work_counters();
        let FrameExecutionPlan::EffectGraph(original) =
            compile_frame_execution_plan(&scene, &source_damage, output_bounds, &registry).unwrap()
        else {
            panic!("uniform-only workload must compile to an effect graph");
        };
        let original_counters = peak_live_work_counters();

        reset_peak_live_work_counters();
        let FrameExecutionPlan::EffectGraph(changed) =
            compile_frame_execution_plan(&changed_scene, &source_damage, output_bounds, &registry)
                .unwrap()
        else {
            panic!("uniform-only workload must compile to an effect graph");
        };
        let changed_counters = peak_live_work_counters();

        println!("C2 uniform-only original={original_counters:?} changed={changed_counters:?}");
        assert_eq!(original_counters.program_lookup_map_builds, 0);
        assert_eq!(original_counters.output_map_builds, 0);
        assert_eq!(changed_counters.program_lookup_map_builds, 0);
        assert_eq!(changed_counters.output_map_builds, 0);
        assert_eq!(
            (
                original.stats.passes,
                original.stats.textures,
                original.stats.peak_live_intermediates
            ),
            (
                changed.stats.passes,
                changed.stats.textures,
                changed.stats.peak_live_intermediates
            )
        );
        assert_eq!(original_counters, changed_counters);
    }

    #[test]
    fn c2_geometry_changes_repeat_graph_work_with_new_texture_geometry() {
        let (scene, registry) = blur_scene();
        let mut changed_instance = scene.instances[0].clone();
        changed_instance.region =
            EffectRegion::from_rect(EffectRect::new(100, 80, 640, 240).unwrap());
        changed_instance.target_bounds = changed_instance.region.bounding_rect().unwrap();
        let changed_scene = ResolvedEffectScene::new(scene.generation, vec![changed_instance]);
        let source_damage = EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap());
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();

        reset_peak_live_work_counters();
        let FrameExecutionPlan::EffectGraph(original) =
            compile_frame_execution_plan(&scene, &source_damage, output_bounds, &registry).unwrap()
        else {
            panic!("original geometry workload must compile to an effect graph");
        };
        let original_counters = peak_live_work_counters();

        reset_peak_live_work_counters();
        let FrameExecutionPlan::EffectGraph(changed) =
            compile_frame_execution_plan(&changed_scene, &source_damage, output_bounds, &registry)
                .unwrap()
        else {
            panic!("changed geometry workload must compile to an effect graph");
        };
        let changed_counters = peak_live_work_counters();

        println!(
            "C2 geometry-animation original={original_counters:?} changed={changed_counters:?}"
        );
        assert_ne!(original.textures, changed.textures);
        assert_eq!(original_counters.graph_compiles, 1);
        assert_eq!(changed_counters.graph_compiles, 1);
        assert_eq!(original_counters.instance_compiles, 1);
        assert_eq!(changed_counters.instance_compiles, 1);
        assert_eq!(original_counters.program_lookup_map_builds, 0);
        assert_eq!(changed_counters.program_lookup_map_builds, 0);
        assert_eq!(original_counters.output_map_builds, 0);
        assert_eq!(changed_counters.output_map_builds, 0);
    }

    #[test]
    fn unrelated_repair_prunes_separated_effect() {
        let (scene, registry) = separated_blur_scene();
        let first = scene.instances[0].clone();
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(1400, 500, 20, 20).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };

        let demand = plan_effect_execution_demand(
            &graph,
            &EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap()),
            false,
        );

        assert_eq!(demand.instances.len(), 1);
        assert_eq!(demand.instances[0].id, first.id);
        assert!(!demand.execution_region.is_empty());
    }

    #[test]
    fn explicit_caller_conservative_demand_keeps_all_visible_effects_live() {
        let (scene, registry) = separated_blur_scene();
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::empty(),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };

        let demand = plan_effect_execution_demand(&graph, &EffectRegion::empty(), true);

        assert_eq!(demand.instances.len(), 2);
        assert!(demand.contains(EffectInstanceId::new(1).unwrap()));
        assert!(demand.contains(EffectInstanceId::new(2).unwrap()));
    }

    #[test]
    fn unknown_dependency_falls_back_to_all_visible_effects() {
        let (scene, registry) = separated_blur_scene();
        let FrameExecutionPlan::EffectGraph(mut graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::empty(),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };
        graph.instances[0].dependencies = vec![EffectInstanceId::new(99).unwrap()];

        let demand = plan_effect_execution_demand(
            &graph,
            &graph.instances[0].output_influence_region,
            false,
        );

        assert_eq!(demand.instances.len(), 2);
        assert!(demand.is_conservative_full());
    }

    #[test]
    fn blur_source_halo_keeps_effect_output_demanded() {
        let (scene, registry) = blur_scene();
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(88, 80, 12, 20).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };

        assert!(graph.final_damage.contains_point(100, 80));
        let demand = plan_effect_execution_demand(&graph, &graph.final_damage, false);
        assert!(demand.contains(EffectInstanceId::new(1).unwrap()));
    }

    #[test]
    fn small_blur_repair_plans_partial_pass_demand() {
        let (scene, registry) = blur_scene();
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &EffectRegion::empty(), output_bounds, &registry)
                .unwrap()
        else {
            panic!("visible blur must compile to an effect graph");
        };
        let repair = EffectRegion::from_rect(EffectRect::new(220, 140, 12, 10).unwrap());
        let demand = plan_effect_execution_demand(&graph, &repair, false);
        let instance = EffectInstanceId::new(1).unwrap();
        let area = |region: &EffectRegion| {
            region.rects().iter().fold(0_u64, |total, rect| {
                total.saturating_add(u64::from(rect.width) * u64::from(rect.height))
            })
        };
        let capture = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::SceneCapture)
            .expect("blur has a capture pass");
        let composite = graph
            .passes
            .iter()
            .find(|pass| pass.instance == instance && pass.kind == RenderPassKind::Composite)
            .expect("blur has a composite pass");
        let capture_demand = demand
            .pass_output_region(capture.id)
            .expect("capture demand is planned");
        let composite_demand = demand
            .pass_output_region(composite.id)
            .expect("composite demand is planned");
        let capture_texture = graph
            .textures
            .iter()
            .find(|texture| texture.source == GraphTextureSource::CapturedScene)
            .expect("blur has a captured scene texture");

        assert!(!composite_demand.is_empty());
        assert!(capture_demand.is_empty() || area(capture_demand) > area(composite_demand));
        assert!(
            area(capture_demand)
                < u64::from(capture_texture.width) * u64::from(capture_texture.height)
        );
        assert!(
            graph
                .passes
                .iter()
                .filter(|pass| pass.instance == instance)
                .all(|pass| demand.pass_output_region(pass.id).is_some())
        );
    }

    #[test]
    fn full_kawase_debug_mode_expands_only_internal_passes() {
        let (scene, registry) = blur_scene();
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &EffectRegion::empty(), output_bounds, &registry)
                .unwrap()
        else {
            panic!("visible blur must compile to an effect graph");
        };
        let repair = EffectRegion::from_rect(EffectRect::new(220, 140, 12, 10).unwrap());
        let demand = plan_effect_execution_demand_with_kawase_mode(&graph, &repair, false, true);

        for pass in graph.passes.iter().filter(|pass| {
            matches!(
                pass.kind,
                RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
            )
        }) {
            let output = graph
                .textures
                .iter()
                .find(|texture| texture.id == pass.output.unwrap())
                .expect("Kawase output texture");
            assert_eq!(
                demand.pass_output_region(pass.id),
                Some(&EffectRegion::from_rect(output.domain)),
                "debug full-Kawase mode must fully execute {:?}",
                pass.kind,
            );
        }

        let capture = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::SceneCapture)
            .expect("blur capture");
        let capture_output = graph
            .textures
            .iter()
            .find(|texture| texture.id == capture.output.expect("capture output"))
            .expect("blur capture texture");
        let capture_demand = demand
            .pass_output_region(capture.id)
            .expect("full-Kawase capture demand");
        for y in capture_output.domain.y..capture_output.domain.bottom() {
            for x in capture_output.domain.x..capture_output.domain.right() {
                assert!(
                    capture_demand.contains_point(x, y),
                    "full internal Kawase demand must propagate to the SceneCapture producer at ({x}, {y})"
                );
            }
        }

        let composite = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Composite)
            .expect("blur composite");
        let composite_demand = demand
            .pass_output_region(composite.id)
            .expect("composite demand");
        let composite_output = graph
            .textures
            .iter()
            .find(|texture| texture.id == composite.output.unwrap())
            .expect("composite output texture");
        assert_ne!(
            composite_demand,
            &EffectRegion::from_rect(composite_output.domain),
            "full internal Kawase must not broaden final visible demand"
        );
    }

    #[test]
    fn partial_kawase_dependency_coverage_reports_every_graph_edge() {
        let (scene, registry) = blur_scene();
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &EffectRegion::empty(), output_bounds, &registry)
                .unwrap()
        else {
            panic!("visible blur must compile to an effect graph");
        };
        let mut repair = EffectRegion::from_rect(EffectRect::new(220, 140, 12, 10).unwrap());
        repair.push(EffectRect::new(350, 200, 8, 9).unwrap());
        let demand = plan_effect_execution_demand(&graph, &repair, false);
        let coverage = debug_effect_dependency_coverage(&graph, &demand);

        assert!(
            coverage.len() >= 4,
            "complete Kawase graph coverage is inspected"
        );
        for edge in coverage {
            let missing = edge.required_input.subtract(&edge.produced_output);
            assert!(
                missing.is_empty(),
                "consumer pass {} samples {:?} from producer pass {}, but only {:?} is proven produced",
                edge.consumer_pass.get(),
                missing,
                edge.producer_pass.get(),
                edge.produced_output,
            );
        }
    }

    #[test]
    fn partial_kawase_dependency_coverage_matches_gles_sampling_oracle() {
        for (visible, scale, output_bounds, repair) in [
            (
                EffectRect::new(180, 130, 100, 80).unwrap(),
                1.0,
                EffectRect::new(0, 0, 512, 384).unwrap(),
                EffectRegion::from_rect(EffectRect::new(228, 168, 4, 4).unwrap()),
            ),
            (
                EffectRect::new(145, 148, 321, 181).unwrap(),
                0.5,
                EffectRect::new(0, 0, 1920, 1080).unwrap(),
                EffectRegion::from_rect(EffectRect::new(647, 901, 12, 10).unwrap()),
            ),
        ] {
            let (scene, registry) =
                blur_scene_with_region_and_scale(EffectRegion::from_rect(visible), scale);
            let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
                &scene,
                &EffectRegion::empty(),
                output_bounds,
                &registry,
            )
            .unwrap() else {
                panic!("visible blur must compile to an effect graph");
            };
            let demand = plan_effect_execution_demand(&graph, &repair, false);
            for edge in debug_effect_dependency_coverage(&graph, &demand) {
                let consumer = graph
                    .passes
                    .iter()
                    .find(|pass| pass.id == edge.consumer_pass)
                    .expect("coverage consumer pass");
                let output_id = consumer.output.expect("coverage consumer output");
                let output = graph
                    .textures
                    .iter()
                    .find(|texture| texture.id == output_id)
                    .expect("coverage consumer texture");
                let input_id = consumer.inputs[0];
                let input = graph
                    .textures
                    .iter()
                    .find(|texture| texture.id == input_id)
                    .expect("coverage input texture");
                let demand_region = demand
                    .pass_output_region(consumer.id)
                    .expect("coverage consumer demand");
                let (radius_x, radius_y, logical_mapping) = match consumer.kind {
                    RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample => {
                        let radius = f64::from(consumer.blur_radius.expect("Kawase radius"));
                        (radius, radius, false)
                    }
                    RenderPassKind::Composite | RenderPassKind::OutputPostProcess => {
                        (0.0, 0.0, true)
                    }
                    _ => continue,
                };
                for demanded in demand_region.rects() {
                    let output_coverage = logical_rect_to_physical_coverage(*demanded, output)
                        .expect("consumer demand rasterizes");
                    let sampled = reference_sampled_texels(
                        consumer.kind,
                        output_coverage,
                        output,
                        input,
                        radius_x,
                        radius_y,
                        logical_mapping,
                        true,
                    );
                    for (x, y) in sampled {
                        assert!(
                            physical_region_contains(&edge.produced_output, input, x, y),
                            "GLES {:?} edge {} -> {} samples unproduced physical texel ({x},{y}); required={:?}, produced={:?}, output={:?}, input={:?}",
                            consumer.kind,
                            edge.producer_pass.get(),
                            edge.consumer_pass.get(),
                            edge.required_input,
                            edge.produced_output,
                            output,
                            input,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn precise_final_seed_stays_within_disconnected_output_influence() {
        let output_texture = GraphTextureId::new(1).unwrap();
        let output_domain = EffectRect::new(0, 0, 500, 10).unwrap();
        let mut output = EffectRegion::from_rect(EffectRect::new(0, 0, 1, 1).unwrap());
        output.push(EffectRect::new(400, 0, 1, 1).unwrap());
        let mut pass = test_pass(1);
        pass.kind = RenderPassKind::Composite;
        pass.output = Some(output_texture);
        pass.damage = repeated_region(EffectRect::new(0, 0, 500, 1).unwrap(), 128);
        let graph = CompiledFrameGraph {
            passes: vec![pass.clone()],
            textures: vec![GraphTexturePlan {
                id: output_texture,
                source: GraphTextureSource::Output,
                width: output_domain.width,
                height: output_domain.height,
                domain: output_domain,
                working_space: EffectWorkingSpace::OutputEncodedSrgb,
                origin: GraphTextureOrigin::BottomLeft,
                first_use: None,
                last_use: None,
            }],
            instances: vec![demand_test_instance(
                1,
                output.clone(),
                output.clone(),
                Vec::new(),
            )],
            final_damage: EffectRegion::empty(),
            stats: RenderGraphCompileStats::default(),
        };

        let demand = plan_effect_execution_demand(
            &graph,
            &EffectRegion::from_rect(EffectRect::new(0, 0, 500, 1).unwrap()),
            false,
        );
        let final_demand = demand
            .pass_output_region(pass.id)
            .expect("final pass demand");

        assert!(region_is_subset_of(final_demand, &output));
        assert!(final_demand.contains_point(0, 0));
        assert!(final_demand.contains_point(400, 0));
        assert!(!final_demand.contains_point(200, 0));
    }

    #[test]
    fn caller_conservative_full_keeps_complete_internal_domains_and_constrains_final() {
        let (scene, registry) = blur_scene();
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &EffectRegion::empty(), output_bounds, &registry)
                .unwrap()
        else {
            panic!("visible blur must compile to an effect graph");
        };

        let caller_conservative_full = true;
        let demand =
            plan_effect_execution_demand(&graph, &EffectRegion::empty(), caller_conservative_full);

        assert!(demand.is_conservative_full());
        assert_eq!(demand.plan_stats().pass_count_selected, graph.passes.len());
        assert_eq!(demand.plan_stats().partial_pass_count, 1);
        assert_eq!(
            demand.plan_stats().full_domain_pass_count,
            graph.passes.len() - 1
        );
        for pass in &graph.passes {
            let output = pass.output.expect("compiled pass output");
            let texture = graph
                .textures
                .iter()
                .find(|texture| texture.id == output)
                .expect("compiled pass output texture");
            let expected = if matches!(
                pass.kind,
                RenderPassKind::Composite | RenderPassKind::OutputPostProcess
            ) {
                pass.damage
                    .union(&graph.instances[0].output_influence_region)
                    .intersect_rect(texture.domain)
            } else {
                EffectRegion::from_rect(texture.domain)
            };
            assert_eq!(demand.pass_output_region(pass.id), Some(&expected));
        }
    }

    #[test]
    fn conservative_final_composite_stays_within_output_influence() {
        let (scene, registry) = blur_scene();
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &EffectRegion::empty(), output_bounds, &registry)
                .unwrap()
        else {
            panic!("visible blur must compile to an effect graph");
        };
        let demand = plan_effect_execution_demand(&graph, &EffectRegion::empty(), true);
        let instance = &graph.instances[0];
        let composite = graph
            .passes
            .iter()
            .find(|pass| pass.instance == instance.id && pass.kind == RenderPassKind::Composite)
            .expect("blur has a composite pass");
        let capture = graph
            .textures
            .iter()
            .find(|texture| texture.source == GraphTextureSource::CapturedScene)
            .expect("blur has an expanded capture domain");
        let composite_demand = demand
            .pass_output_region(composite.id)
            .expect("composite demand is planned");
        let expected = composite
            .damage
            .union(&instance.output_influence_region)
            .intersect_rect(output_bounds);

        assert_eq!(
            capture.domain,
            expected_conservative_capture_domain(
                &registry,
                scene.instances[0].program,
                &scene.instances[0].region,
                output_bounds,
            )
        );
        assert_eq!(
            instance.output_influence_region,
            EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap())
        );
        assert_eq!(composite_demand, &expected);
        assert_ne!(composite_demand, &EffectRegion::from_rect(output_bounds));
        assert!(!composite_demand.contains_point(capture.domain.x, capture.domain.y));
        assert!(composite_demand.contains_point(100, 80));
    }

    #[test]
    fn precise_and_conservative_repaints_keep_composite_extent_equal() {
        let (scene, registry) = blur_scene();
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &EffectRegion::empty(), output_bounds, &registry)
                .unwrap()
        else {
            panic!("visible blur must compile to an effect graph");
        };
        let visible = graph.instances[0].output_influence_region.clone();
        let composite = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Composite)
            .expect("blur has a composite pass");

        let precise = plan_effect_execution_demand(&graph, &visible, false);
        let conservative = plan_effect_execution_demand(&graph, &EffectRegion::empty(), true);
        let full_then_precise = (
            plan_effect_execution_demand(&graph, &EffectRegion::empty(), true),
            plan_effect_execution_demand(&graph, &visible, false),
        );
        let precise_then_full = (
            plan_effect_execution_demand(&graph, &visible, false),
            plan_effect_execution_demand(&graph, &EffectRegion::empty(), true),
        );
        let precise_composite = precise
            .pass_output_region(composite.id)
            .expect("precise composite demand");
        let conservative_composite = conservative
            .pass_output_region(composite.id)
            .expect("conservative composite demand");

        assert_eq!(precise_composite, conservative_composite);
        assert_eq!(precise_composite, &visible);
        assert_eq!(
            full_then_precise
                .0
                .pass_output_region(composite.id)
                .expect("full-first composite demand"),
            precise_then_full
                .1
                .pass_output_region(composite.id)
                .expect("full-second composite demand")
        );
        assert_eq!(
            full_then_precise
                .1
                .pass_output_region(composite.id)
                .expect("precise-second composite demand"),
            precise_then_full
                .0
                .pass_output_region(composite.id)
                .expect("precise-first composite demand")
        );
        assert!(!precise_composite.contains_point(76, 56));
        assert!(!conservative_composite.contains_point(444, 300));
    }

    #[test]
    fn zero_footprint_local_stage_propagates_unchanged() {
        let (scene, registry) = fused_local_stage_scene(1);
        let region = EffectRegion::from_rect(EffectRect::new(10, 10, 20, 20).unwrap());
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &region,
            EffectRect::new(0, 0, 100, 100).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("local stage must compile to an effect graph");
        };
        let demand = plan_effect_execution_demand(&graph, &region, false);
        let local_passes = graph
            .passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::Fragment)
            .collect::<Vec<_>>();
        assert!(!local_passes.is_empty());
        let first = demand
            .pass_output_region(local_passes[0].id)
            .expect("local stage demand");
        for pass in local_passes {
            assert_eq!(demand.pass_output_region(pass.id), Some(first));
        }
    }

    #[test]
    fn custom_fragment_declared_footprint_expands_upstream() {
        let backdrop = EffectNodeId::new(1).unwrap();
        let custom = EffectNodeId::new(2).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(19).unwrap(),
            nodes: vec![
                EffectNode::source(backdrop, EffectSource::Backdrop),
                EffectNode::custom_fragment(
                    custom,
                    backdrop,
                    CustomFragmentSpec {
                        shader: ShaderModuleId::new(19).unwrap(),
                        declared_footprint: EffectFootprint::symmetric(6),
                        uniforms: Vec::new(),
                        auxiliary_inputs: Vec::new(),
                    },
                )
                .unwrap(),
            ],
            output: custom,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        let mut registry = EffectRegistry::empty();
        registry.insert(program).unwrap();
        let visible = EffectRegion::from_rect(EffectRect::new(300, 200, 80, 60).unwrap());
        let scene = ResolvedEffectScene::new(
            1,
            vec![test_instance(
                EffectProgramId::new(19).unwrap(),
                1,
                visible.clone(),
            )],
        );
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &visible,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("custom fragment must compile to an effect graph");
        };
        let demand = plan_effect_execution_demand(&graph, &visible, false);
        let custom_pass = graph
            .passes
            .iter()
            .find(|pass| {
                pass.kind == RenderPassKind::Fragment
                    && matches!(pass.stage, Some(EffectNodeKind::CustomFragment(_)))
            })
            .expect("custom fragment pass");
        let capture_pass = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::SceneCapture)
            .expect("custom fragment capture pass");
        assert!(
            region_area(
                demand
                    .pass_output_region(capture_pass.id)
                    .expect("capture demand")
            ) > region_area(
                demand
                    .pass_output_region(custom_pass.id)
                    .expect("custom demand")
            )
        );
    }

    #[test]
    fn scaled_composite_includes_linear_filter_neighbors() {
        let instance = EffectInstanceId::new(1).unwrap();
        let capture = GraphTextureId::new(1).unwrap();
        let downsample = GraphTextureId::new(2).unwrap();
        let downsampled = GraphTextureId::new(3).unwrap();
        let upsample = GraphTextureId::new(4).unwrap();
        let effect = GraphTextureId::new(5).unwrap();
        let output = GraphTextureId::new(6).unwrap();
        let output_domain = EffectRect::new(0, 0, 1921, 1081).unwrap();
        let effect_domain = output_domain;
        let visible = EffectRegion::from_rect(EffectRect::new(500, 250, 801, 501).unwrap());
        let mut downsample_pass = test_pass(2);
        downsample_pass.kind = RenderPassKind::DualKawaseDownsample;
        downsample_pass.instance = instance;
        downsample_pass.inputs = vec![capture];
        downsample_pass.output = Some(downsample);
        downsample_pass.blur_radius = Some(4.0);
        let mut second_downsample_pass = test_pass(3);
        second_downsample_pass.kind = RenderPassKind::DualKawaseDownsample;
        second_downsample_pass.instance = instance;
        second_downsample_pass.inputs = vec![downsample];
        second_downsample_pass.output = Some(downsampled);
        second_downsample_pass.blur_radius = Some(4.0);
        let mut first_upsample_pass = test_pass(4);
        first_upsample_pass.kind = RenderPassKind::DualKawaseUpsample;
        first_upsample_pass.instance = instance;
        first_upsample_pass.inputs = vec![downsampled];
        first_upsample_pass.output = Some(upsample);
        first_upsample_pass.blur_radius = Some(4.0);
        let mut second_upsample_pass = test_pass(5);
        second_upsample_pass.kind = RenderPassKind::DualKawaseUpsample;
        second_upsample_pass.instance = instance;
        second_upsample_pass.inputs = vec![upsample];
        second_upsample_pass.output = Some(effect);
        second_upsample_pass.blur_radius = Some(4.0);
        let mut composite = test_pass(6);
        composite.kind = RenderPassKind::Composite;
        composite.instance = instance;
        composite.inputs = vec![effect];
        composite.output = Some(output);
        let final_effect_pass_id = second_upsample_pass.id;
        let mut scene_capture = test_pass(1);
        scene_capture.kind = RenderPassKind::SceneCapture;
        scene_capture.instance = instance;
        scene_capture.output = Some(capture);

        let texture = |id, source, domain, width, height| GraphTexturePlan {
            id,
            source,
            width,
            height,
            domain,
            working_space: EffectWorkingSpace::LinearSrgb,
            origin: GraphTextureOrigin::BottomLeft,
            first_use: None,
            last_use: None,
        };
        let graph = CompiledFrameGraph {
            passes: vec![
                scene_capture,
                downsample_pass,
                second_downsample_pass,
                first_upsample_pass,
                second_upsample_pass,
                composite.clone(),
            ],
            textures: vec![
                texture(
                    capture,
                    GraphTextureSource::CapturedScene,
                    EffectRect::new(476, 226, 849, 549).unwrap(),
                    849,
                    549,
                ),
                texture(
                    downsample,
                    GraphTextureSource::Intermediate,
                    EffectRect::new(476, 226, 849, 549).unwrap(),
                    425,
                    275,
                ),
                texture(
                    downsampled,
                    GraphTextureSource::Intermediate,
                    EffectRect::new(476, 226, 849, 549).unwrap(),
                    213,
                    138,
                ),
                texture(
                    upsample,
                    GraphTextureSource::Intermediate,
                    EffectRect::new(476, 226, 849, 549).unwrap(),
                    425,
                    275,
                ),
                texture(
                    effect,
                    GraphTextureSource::Intermediate,
                    effect_domain,
                    961,
                    541,
                ),
                texture(
                    output,
                    GraphTextureSource::Output,
                    output_domain,
                    1921,
                    1081,
                ),
            ],
            instances: vec![CompiledEffectInstance {
                sample_radius: (0, 0),
                semantic_signature: 0,
                id: instance,
                frame_demand: EffectFrameDemand::OnDamage,
                output_influence_region: visible.clone(),
                capture_region: EffectRegion::from_rect(
                    EffectRect::new(476, 226, 849, 549).unwrap(),
                ),
                dependencies: Vec::new(),
            }],
            final_damage: EffectRegion::empty(),
            stats: Default::default(),
        };
        let demand = plan_effect_execution_demand(&graph, &visible, false);
        let required = demand
            .pass_output_region(final_effect_pass_id)
            .expect("scaled effect texture demand");

        assert!(required.contains_point(498, 248));
        assert!(required.contains_point(1303, 752));
        assert!(required.rects().iter().any(|rect| rect.x < 500));
        assert!(required.rects().iter().any(|rect| rect.right() > 1301));
    }

    #[test]
    fn frame_1721_rasterized_downsample_output_requires_produced_row_747() {
        let input = sampling_texture(
            1,
            GraphTextureSource::CapturedScene,
            EffectRect::new(145, 148, 1112, 873).unwrap(),
            1112,
            873,
        );
        let output = sampling_texture(
            2,
            GraphTextureSource::Intermediate,
            EffectRect::new(145, 148, 1112, 873).unwrap(),
            556,
            437,
        );
        let pass = sampling_pass(
            2,
            RenderPassKind::DualKawaseDownsample,
            input.id,
            output.id,
            4.0,
        );
        let demanded_output = EffectRegion::from_rect(EffectRect::new(647, 901, 610, 120).unwrap());
        let output_coverage =
            logical_rect_to_physical_coverage(demanded_output.rects()[0], &output)
                .expect("frame-1721 demand rasterizes");

        assert_eq!(
            output_coverage,
            GraphTexturePhysicalRect {
                left: 251,
                top: 376,
                right: 556,
                bottom: 437,
            }
        );
        let sampled_row = (((f64::from(output_coverage.top) + 0.5) * f64::from(input.height)
            / f64::from(output.height))
            - 0.5
            - 4.0)
            .floor() as u32;
        assert_eq!(
            sampled_row, 747,
            "row 376's negative Kawase tap reaches row 747"
        );

        let planned = required_input_region(&pass, &demanded_output, &output, &input)
            .expect("frame-1721 demand maps to a producer region");
        let planned_physical_top = planned
            .rects()
            .iter()
            .filter_map(|rect| logical_rect_to_physical_coverage(*rect, &input))
            .map(|coverage| coverage.top)
            .min()
            .expect("planned producer region is non-empty");
        let planned_physical_left = planned
            .rects()
            .iter()
            .filter_map(|rect| logical_rect_to_physical_coverage(*rect, &input))
            .map(|coverage| coverage.left)
            .min()
            .expect("planned producer region is non-empty");
        assert_eq!(planned_physical_top, 747);
        assert!(
            physical_region_contains(&planned, &input, planned_physical_left, sampled_row),
            "every texel sampled by rasterized row {} must be produced; planned producer coverage starts at physical row {planned_physical_top}, leaving row {sampled_row} undefined",
            output_coverage.top
        );
    }

    #[test]
    fn raster_aware_kawase_demand_covers_exhaustive_edge_oracle() {
        for input_width in 1..=16 {
            for input_height in 1..=16 {
                assert_sample_coverage(
                    RenderPassKind::DualKawaseDownsample,
                    input_width,
                    input_height,
                    input_width.div_ceil(2),
                    input_height.div_ceil(2),
                    (145, 148),
                    (145, 148),
                    false,
                );
            }
        }

        for (input_width, input_height, output_width, output_height) in [
            (1112, 873, 556, 437),
            (1112, 873, 278, 219),
            (873, 437, 437, 219),
            (437, 321, 219, 161),
            (321, 181, 161, 91),
            (321, 181, 81, 46),
            (181, 91, 91, 46),
        ] {
            assert_sample_coverage(
                RenderPassKind::DualKawaseDownsample,
                input_width,
                input_height,
                output_width,
                output_height,
                (145, 148),
                (145, 148),
                false,
            );
        }

        for (input_width, input_height, output_width, output_height) in [
            (1, 1, 2, 2),
            (2, 3, 4, 6),
            (81, 46, 161, 91),
            (219, 161, 437, 321),
            (437, 219, 873, 437),
        ] {
            assert_sample_coverage(
                RenderPassKind::DualKawaseUpsample,
                input_width,
                input_height,
                output_width,
                output_height,
                (145, 148),
                (145, 148),
                false,
            );
        }
    }

    #[test]
    fn scaled_blur_graph_uses_raster_aware_dimensions_for_odd_domains() {
        let domain = EffectRect::new(145, 148, 321, 181).unwrap();
        let (scene, registry) =
            blur_scene_with_region_and_scale(EffectRegion::from_rect(domain), 0.5);
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::from_rect(domain),
            domain,
            &registry,
        )
        .unwrap() else {
            panic!("scaled blur must compile to an effect graph");
        };
        let blur_dimensions = graph
            .passes
            .iter()
            .filter(|pass| {
                matches!(
                    pass.kind,
                    RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
                )
            })
            .map(|pass| {
                let output = graph
                    .textures
                    .iter()
                    .find(|texture| texture.id == pass.output.unwrap())
                    .expect("scaled blur pass output texture");
                (pass.kind, output.width, output.height)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            blur_dimensions,
            vec![
                (RenderPassKind::DualKawaseDownsample, 81, 46),
                (RenderPassKind::DualKawaseDownsample, 41, 23),
                (RenderPassKind::DualKawaseUpsample, 81, 46),
                (RenderPassKind::DualKawaseUpsample, 161, 91),
            ]
        );
    }

    #[test]
    fn raster_aware_logical_mapping_covers_translated_non_unit_scale_oracle() {
        for kind in [RenderPassKind::NormalizeInput, RenderPassKind::Composite] {
            assert_sample_coverage(kind, 5, 4, 8, 6, (0, 0), (13, 17), true);
            assert_sample_coverage(kind, 7, 5, 11, 9, (0, 0), (145, 148), true);
        }
    }

    #[test]
    fn odd_blur_dimensions_round_outward_and_clip_to_capture_domain() {
        let visible = EffectRegion::from_rect(EffectRect::new(101, 79, 321, 181).unwrap());
        let (scene, registry) = blur_scene_with_region(visible.clone());
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &visible,
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("odd-sized blur must compile to an effect graph");
        };
        let repair = EffectRegion::from_rect(EffectRect::new(180, 120, 9, 7).unwrap());
        let demand = plan_effect_execution_demand(&graph, &repair, false);
        let capture_pass = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::SceneCapture)
            .expect("blur capture pass");
        let capture_texture = graph
            .textures
            .iter()
            .find(|texture| texture.id == capture_pass.output.unwrap())
            .expect("blur capture texture");
        let capture_demand = demand
            .pass_output_region(capture_pass.id)
            .expect("capture demand");
        assert!(capture_demand.rects().iter().all(|rect| {
            rect.x >= capture_texture.domain.x
                && rect.y >= capture_texture.domain.y
                && rect.right() <= capture_texture.domain.right()
                && rect.bottom() <= capture_texture.domain.bottom()
        }));
        assert!(demand.plan_stats().max_pass_region_rect_count <= MAX_EFFECT_REGION_RECTS);
    }

    #[test]
    fn translated_domains_preserve_relative_pass_demand() {
        let first_visible = EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap());
        let second_visible = translated_region(&first_visible, 400, 220);
        let (first_scene, registry) = blur_scene_with_region(first_visible.clone());
        let (second_scene, _) = blur_scene_with_region(second_visible.clone());
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let FrameExecutionPlan::EffectGraph(first_graph) =
            compile_frame_execution_plan(&first_scene, &first_visible, output_bounds, &registry)
                .unwrap()
        else {
            panic!("first blur must compile to an effect graph");
        };
        let FrameExecutionPlan::EffectGraph(second_graph) =
            compile_frame_execution_plan(&second_scene, &second_visible, output_bounds, &registry)
                .unwrap()
        else {
            panic!("translated blur must compile to an effect graph");
        };
        let first_repair = EffectRegion::from_rect(EffectRect::new(120, 100, 12, 10).unwrap());
        let second_repair = translated_region(&first_repair, 400, 220);
        let first_demand = plan_effect_execution_demand(&first_graph, &first_repair, false);
        let second_demand = plan_effect_execution_demand(&second_graph, &second_repair, false);
        assert_eq!(first_graph.passes.len(), second_graph.passes.len());
        for (first_pass, second_pass) in first_graph.passes.iter().zip(&second_graph.passes) {
            let first_region = first_demand.pass_output_region(first_pass.id).unwrap();
            let second_region = second_demand.pass_output_region(second_pass.id).unwrap();
            assert_eq!(
                relative_rects(first_region, 0, 0),
                relative_rects(second_region, 400, 220)
            );
        }
    }

    #[test]
    fn fragmented_pass_demand_stays_within_effect_region_bound() {
        let (scene, registry) = blur_scene();
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::empty(),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible blur must compile to an effect graph");
        };
        let mut repair = EffectRegion::empty();
        for index in 0..MAX_EFFECT_REGION_RECTS {
            repair.push(
                EffectRect::new(
                    110 + (index as i32 % 16) * 12,
                    90 + (index as i32 / 16) * 12,
                    4,
                    4,
                )
                .unwrap(),
            );
        }
        let demand = plan_effect_execution_demand(&graph, &repair, false);

        assert!(
            demand
                .passes
                .iter()
                .all(|pass| pass.output_region.rects().len() <= MAX_EFFECT_REGION_RECTS)
        );
        assert!(demand.plan_stats().max_pass_region_rect_count <= MAX_EFFECT_REGION_RECTS);
        assert!(demand.plan_stats().pass_dependency_propagations <= graph.passes.len() * 2);
    }

    #[test]
    fn transitive_backdrop_dependencies_keep_the_earliest_effect_live() {
        let (scene, registry) = blur_scene();
        let mut first = scene.instances[0].clone();
        first.region = EffectRegion::from_rect(EffectRect::new(100, 80, 20, 180).unwrap());
        first.target_bounds = first.region.bounding_rect().unwrap();
        let mut second = first.clone();
        second.id = EffectInstanceId::new(2).unwrap();
        second.region = EffectRegion::from_rect(EffectRect::new(190, 80, 20, 180).unwrap());
        second.target_bounds = second.region.bounding_rect().unwrap();
        let mut third = second.clone();
        third.id = EffectInstanceId::new(3).unwrap();
        third.region = EffectRegion::from_rect(EffectRect::new(280, 80, 20, 180).unwrap());
        third.target_bounds = third.region.bounding_rect().unwrap();
        let scene = ResolvedEffectScene::new(1, vec![first, second, third]);
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::empty(),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };

        // The adjacent 70 px gaps are inside the 88 px conservative radius;
        // C's capture starts 72 px beyond A's right edge.
        let first_id = EffectInstanceId::new(1).unwrap();
        let second_id = EffectInstanceId::new(2).unwrap();
        assert_eq!(graph.instances[1].dependencies, vec![first_id]);
        assert_eq!(graph.instances[2].dependencies, vec![second_id]);
        let demand = plan_effect_execution_demand(
            &graph,
            &EffectRegion::from_rect(EffectRect::new(280, 80, 20, 180).unwrap()),
            false,
        );
        assert_eq!(demand.instances.len(), 3);
    }

    #[test]
    fn regional_solver_prunes_compiled_but_runtime_empty_backdrop_dependencies() {
        let (_, registry) = blur_scene();
        let make_instance = |id, surface, rect| {
            let region = EffectRegion::from_rect(rect);
            ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(id).unwrap(),
                program: EffectProgramId::new(1).unwrap(),
                anchor: EffectAnchor::BeforeSurface(surface),
                target_bounds: rect,
                region,
                parameter_block: EffectParameterBlock::default(),
                coverage: None,
                signature: id,
                frame_demand: EffectFrameDemand::OnDamage,
                visual_group: None,
                anchor_scope: EffectAnchorScope::VisualGroup,
                backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                scene_order: EffectSceneOrder {
                    group_order: 0,
                    surface_order: surface,
                    phase: 0,
                },
            }
        };
        let first = make_instance(1, 1, EffectRect::new(500, 300, 20, 20).unwrap());
        let second = make_instance(2, 2, EffectRect::new(780, 300, 20, 20).unwrap());
        let consumer = make_instance(3, 3, EffectRect::new(500, 300, 320, 180).unwrap());
        let scene = ResolvedEffectScene::new(1, vec![first, second, consumer]);
        let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &EffectRegion::empty(), output_bounds, &registry)
                .unwrap()
        else {
            panic!("overlapping backdrop effects must compile to an effect graph");
        };
        let first_id = EffectInstanceId::new(1).unwrap();
        let second_id = EffectInstanceId::new(2).unwrap();
        let consumer_id = EffectInstanceId::new(3).unwrap();
        assert!(graph.instances[2].dependencies.contains(&first_id));
        assert!(graph.instances[2].dependencies.contains(&second_id));
        assert!(graph.instances[2].capture_region.contains_point(785, 305));
        assert!(graph.instances[2].capture_region.contains_point(505, 305));

        let repair = EffectRegion::from_rect(EffectRect::new(502, 302, 2, 2).unwrap());
        let (legacy, _) = plan_effect_execution_demand_with_policy_and_diagnostics(
            &graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Legacy,
        );
        let (regional, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
            &graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        );

        assert_eq!(
            legacy
                .instances
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            vec![first_id, second_id, consumer_id]
        );
        assert_eq!(
            legacy.passes.iter().map(|pass| pass.id).collect::<Vec<_>>(),
            graph.passes.iter().map(|pass| pass.id).collect::<Vec<_>>()
        );
        let expected_first_output = graph.instances[0].output_influence_region.union(&repair);
        assert!(semantically_equal_regions(
            legacy.output_region(first_id).unwrap(),
            &expected_first_output
        ));
        assert_eq!(
            legacy.output_region(second_id),
            Some(&graph.instances[1].output_influence_region)
        );
        assert!(semantically_equal_regions(
            legacy.output_region(consumer_id).unwrap(),
            &repair.intersect(&graph.instances[2].output_influence_region)
        ));
        assert!(!legacy.instance_is_conservative_full(first_id));
        assert!(!legacy.instance_is_conservative_full(second_id));
        assert!(!legacy.instance_is_conservative_full(consumer_id));
        assert!(regional.contains(first_id));
        assert!(!regional.contains(second_id));
        assert!(regional.contains(consumer_id));
        let consumer_capture = graph
            .passes
            .iter()
            .find(|pass| pass.instance == consumer_id && pass.kind == RenderPassKind::SceneCapture)
            .unwrap();
        let capture_demand = regional.pass_output_region(consumer_capture.id).unwrap();
        assert!(!capture_demand.contains_point(785, 305));
        assert!(capture_demand.contains_point(505, 305));
        let propagated_first =
            capture_demand.intersect(&graph.instances[0].output_influence_region);
        let direct_first = repair.intersect(&graph.instances[0].output_influence_region);
        let expected_first = propagated_first.union(&direct_first);
        assert!(semantically_equal_regions(
            regional.output_region(first_id).unwrap(),
            &expected_first
        ));
        assert!(
            capture_demand.bounding_rect().unwrap().width
                < graph.instances[2]
                    .capture_region
                    .bounding_rect()
                    .unwrap()
                    .width
        );
        assert!(!regional.is_conservative_full());
        assert!(!diagnostics.regional_fallback);
        assert!(
            regional
                .passes
                .iter()
                .all(|pass| !pass.output_region.is_empty())
        );
    }

    fn causal_blur_graph(regions: &[EffectRect]) -> CompiledFrameGraph {
        let (_, registry) = blur_scene();
        let program_id = EffectProgramId::new(1).unwrap();
        causal_blur_graph_with_programs(regions, &vec![program_id; regions.len()], &registry)
    }

    fn causal_blur_graph_with_radii(regions: &[EffectRect], radii: &[f32]) -> CompiledFrameGraph {
        assert_eq!(regions.len(), radii.len());
        let mut registry = EffectRegistry::empty();
        for (index, radius) in radii.iter().copied().enumerate() {
            let id = u64::try_from(index + 1).unwrap();
            let source = EffectNodeId::new(1).unwrap();
            let blur = EffectNodeId::new(2).unwrap();
            let program = EffectProgram {
                id: EffectProgramId::new(id).unwrap(),
                nodes: vec![
                    EffectNode::source(source, EffectSource::Backdrop),
                    EffectNode::dual_kawase(
                        blur,
                        source,
                        DualKawaseBlurSpec::new(radius, 2, 1.0).unwrap(),
                    ),
                ],
                output: blur,
                working_space: EffectWorkingSpace::LinearSrgb,
                alpha_mode: EffectAlphaMode::Opaque,
                outsets: EffectOutsets::ZERO,
                frame_demand: EffectFrameDemand::OnDamage,
                failure_policy: EffectFailurePolicy::Passthrough,
            };
            registry
                .insert(validate_effect_program(program).unwrap())
                .unwrap();
        }
        let program_ids = (1..=regions.len())
            .map(|id| EffectProgramId::new(u64::try_from(id).unwrap()).unwrap())
            .collect::<Vec<_>>();
        causal_blur_graph_with_programs(regions, &program_ids, &registry)
    }

    fn causal_blur_graph_with_programs(
        regions: &[EffectRect],
        program_ids: &[EffectProgramId],
        registry: &EffectRegistry,
    ) -> CompiledFrameGraph {
        assert_eq!(regions.len(), program_ids.len());
        let instances = regions
            .iter()
            .copied()
            .enumerate()
            .map(|(index, rect)| {
                let id = u64::try_from(index + 1).unwrap();
                let surface = u32::try_from(index + 1).unwrap();
                ResolvedEffectInstance {
                    stable_backdrop_signature: None,
                    composite_opacity: None,
                    id: EffectInstanceId::new(id).unwrap(),
                    program: program_ids[index],
                    anchor: EffectAnchor::BeforeSurface(surface),
                    target_bounds: rect,
                    region: EffectRegion::from_rect(rect),
                    parameter_block: EffectParameterBlock::default(),
                    coverage: None,
                    signature: id,
                    frame_demand: EffectFrameDemand::OnDamage,
                    visual_group: None,
                    anchor_scope: EffectAnchorScope::VisualGroup,
                    backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                    scene_order: EffectSceneOrder {
                        group_order: 0,
                        surface_order: surface,
                        phase: 0,
                    },
                }
            })
            .collect();
        let scene = ResolvedEffectScene::new(1, instances);
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::empty(),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            registry,
        )
        .unwrap() else {
            panic!("visible blur effects must compile to an effect graph");
        };
        graph
    }

    #[test]
    fn regional_full_output_repair_selects_the_same_graph_work_as_legacy() {
        let graph = causal_blur_graph(&[
            EffectRect::new(500, 300, 20, 20).unwrap(),
            EffectRect::new(780, 300, 20, 20).unwrap(),
            EffectRect::new(500, 300, 320, 180).unwrap(),
        ]);
        let full_repair = EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap());
        let legacy = plan_effect_execution_demand_with_policy(
            &graph,
            &full_repair,
            false,
            false,
            EffectDemandPlannerPolicy::Legacy,
        );
        let (regional, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
            &graph,
            &full_repair,
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        );

        assert!(!diagnostics.regional_fallback);
        assert!(
            graph
                .passes
                .iter()
                .any(|pass| pass.kind == RenderPassKind::DualKawaseDownsample)
        );
        assert_eq!(
            regional
                .instances
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            legacy
                .instances
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            regional
                .passes
                .iter()
                .map(|pass| pass.id)
                .collect::<Vec<_>>(),
            legacy.passes.iter().map(|pass| pass.id).collect::<Vec<_>>()
        );
        assert_eq!(
            regional.plan_stats().pass_count_selected,
            legacy.plan_stats().pass_count_selected
        );

        for demand in [&legacy, &regional] {
            assert!(!demand.is_conservative_full());
            assert_eq!(demand.instances.len(), graph.instances.len());
            assert!(demand.plan_stats().partial_pass_count > 0);
            assert_eq!(demand.plan_stats().pass_conservative_fallbacks, 0);
            assert!(
                demand.plan_stats().full_domain_pass_count
                    < demand.plan_stats().pass_count_selected
            );
            let internal_kawase_passes = graph
                .passes
                .iter()
                .filter(|pass| {
                    matches!(
                        pass.kind,
                        RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
                    )
                })
                .collect::<Vec<_>>();
            assert!(!internal_kawase_passes.is_empty());
            assert!(internal_kawase_passes.iter().any(|pass| {
                let output = pass.output.expect("compiled Kawase output");
                let texture = graph
                    .textures
                    .iter()
                    .find(|texture| texture.id == output)
                    .expect("compiled Kawase output texture");
                demand
                    .pass_output_region(pass.id)
                    .is_some_and(|region| !full_region_is_demanded(region, texture.domain))
            }));

            for instance in &graph.instances {
                let final_pass = graph
                    .passes
                    .iter()
                    .rev()
                    .find(|pass| {
                        pass.instance == instance.id
                            && matches!(
                                pass.kind,
                                RenderPassKind::Composite | RenderPassKind::OutputPostProcess
                            )
                    })
                    .expect("each visible effect has a final output pass");
                let final_region = demand
                    .pass_output_region(final_pass.id)
                    .expect("selected final output pass has a demand");
                assert!(region_is_subset_of(
                    &instance.output_influence_region,
                    final_region
                ));
            }

            let mut checked_reverse_dependency = false;
            for pass in &graph.passes {
                let Some(demanded_output) = demand.pass_output_region(pass.id) else {
                    continue;
                };
                if demanded_output.is_empty() {
                    continue;
                }
                let Some(output_id) = pass.output else {
                    continue;
                };
                let Some(output_texture) = graph.textures.iter().find(|t| t.id == output_id) else {
                    continue;
                };

                for input_id in &pass.inputs {
                    let Some(input_texture) = graph.textures.iter().find(|t| t.id == *input_id)
                    else {
                        continue;
                    };
                    let Some(producer) = graph.passes.iter().find(|candidate| {
                        candidate.instance == pass.instance && candidate.output == Some(*input_id)
                    }) else {
                        continue;
                    };
                    let required =
                        required_input_region(pass, demanded_output, output_texture, input_texture)
                            .expect("compiled dependency has representable required input demand");
                    if required.is_empty() {
                        continue;
                    }
                    let producer_demand = demand
                        .pass_output_region(producer.id)
                        .expect("required producer pass has a planned demand");
                    assert!(region_is_subset_of(&required, producer_demand));
                    checked_reverse_dependency = true;
                }
            }
            assert!(checked_reverse_dependency);
        }
    }

    #[test]
    fn regional_transitive_checkpoint_demand_flows_in_reverse_pass_order() {
        // C's radius-4 capture reaches 88 px left and only touches A, so the
        // compiled graph has no direct C -> A edge. B uses a broader radius-8
        // blur: C's sampled demand reaches B, then B's sampled demand reaches
        // A. This keeps the Regional test about pass-order propagation rather
        // than relying on aggregate captures to create a direct edge.
        let a = EffectRect::new(100, 300, 20, 30).unwrap();
        let b = EffectRect::new(170, 300, 20, 60).unwrap();
        let c = EffectRect::new(208, 300, 20, 60).unwrap();
        let graph = causal_blur_graph_with_radii(&[a, b, c], &[4.0, 8.0, 4.0]);
        let first = EffectInstanceId::new(1).unwrap();
        let second = EffectInstanceId::new(2).unwrap();
        let third = EffectInstanceId::new(3).unwrap();
        assert_eq!(graph.instances[1].dependencies, vec![first]);
        assert_eq!(graph.instances[2].dependencies, vec![second]);

        let mut repair = EffectRegion::empty();
        for (x, y) in [(210, 310), (212, 330), (214, 350)] {
            repair.push(EffectRect::new(x, y, 2, 2).unwrap());
        }
        let (regional, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
            &graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        );
        assert!(!diagnostics.regional_fallback);
        assert!(regional.contains(first));
        assert!(regional.contains(second));
        assert!(regional.contains(third));
        assert_eq!(regional.plan_stats().causal_dependency_edges_considered, 2);
        assert_eq!(regional.plan_stats().causal_dependency_propagations, 2);
        let first_capture = graph
            .passes
            .iter()
            .find(|pass| pass.instance == first && pass.kind == RenderPassKind::SceneCapture)
            .unwrap();
        assert!(
            regional
                .pass_output_region(first_capture.id)
                .is_some_and(|region| region.intersects_rect(a))
        );
        let second_capture = graph
            .passes
            .iter()
            .find(|pass| pass.instance == second && pass.kind == RenderPassKind::SceneCapture)
            .unwrap();
        assert!(
            regional
                .pass_output_region(second_capture.id)
                .is_some_and(|region| !region.is_empty())
        );
    }

    #[test]
    fn regional_fragmented_repairs_stay_bounded_and_prune_unrelated_effects() {
        let graph = causal_blur_graph(&[EffectRect::new(100, 80, 320, 180).unwrap()]);
        let mut fragmented_repair = EffectRegion::empty();
        for index in 0..MAX_EFFECT_REGION_RECTS {
            fragmented_repair.push(
                EffectRect::new(
                    110 + (index as i32 % 16) * 12,
                    90 + (index as i32 / 16) * 12,
                    4,
                    4,
                )
                .unwrap(),
            );
        }
        let fragmented = plan_effect_execution_demand_with_policy(
            &graph,
            &fragmented_repair,
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        );
        assert!(!fragmented.plan_stats().regional_fallback);
        assert!(
            fragmented
                .passes
                .iter()
                .all(|pass| pass.output_region.rects().len() <= MAX_EFFECT_REGION_RECTS)
        );
        assert!(fragmented.plan_stats().max_pass_region_rect_count <= MAX_EFFECT_REGION_RECTS);

        let separated = causal_blur_graph(&[
            EffectRect::new(100, 80, 320, 180).unwrap(),
            EffectRect::new(1400, 500, 320, 180).unwrap(),
        ]);
        let first_id = EffectInstanceId::new(1).unwrap();
        let second_id = EffectInstanceId::new(2).unwrap();
        let local = plan_effect_execution_demand_with_policy(
            &separated,
            &EffectRegion::from_rect(EffectRect::new(110, 90, 8, 8).unwrap()),
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        );
        assert!(!local.plan_stats().regional_fallback);
        assert!(local.contains(first_id));
        assert!(!local.contains(second_id));
    }

    #[test]
    fn regional_full_kawase_expands_before_propagating_capture_input() {
        let graph = causal_blur_graph(&[EffectRect::new(100, 80, 320, 180).unwrap()]);
        let repair = EffectRegion::from_rect(EffectRect::new(120, 100, 7, 9).unwrap());
        let (demand, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
            &graph,
            &repair,
            false,
            true,
            EffectDemandPlannerPolicy::Regional,
        );
        assert!(!diagnostics.regional_fallback);
        for pass in graph.passes.iter().filter(|pass| {
            matches!(
                pass.kind,
                RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
            )
        }) {
            assert_eq!(
                demand.pass_output_region(pass.id),
                Some(&full_pass_region(&graph, pass))
            );
        }
        let capture = graph
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::SceneCapture)
            .unwrap();
        let capture_output = graph
            .textures
            .iter()
            .find(|texture| Some(texture.id) == capture.output)
            .unwrap();
        assert_eq!(
            demand.pass_output_region(capture.id),
            Some(&EffectRegion::from_rect(capture_output.domain))
        );
    }

    #[test]
    fn regional_planner_falls_back_to_legacy_for_malformed_checkpoint_edges() {
        let mut graph = causal_blur_graph(&[
            EffectRect::new(500, 300, 20, 20).unwrap(),
            EffectRect::new(780, 300, 20, 20).unwrap(),
            EffectRect::new(500, 300, 320, 180).unwrap(),
        ]);
        let consumer_capture = graph
            .passes
            .iter_mut()
            .find(|pass| {
                pass.instance == EffectInstanceId::new(3).unwrap()
                    && pass.kind == RenderPassKind::SceneCapture
            })
            .unwrap();
        consumer_capture
            .checkpoint_dependencies
            .push(GraphPassId::new(65_000).unwrap());
        let repair = EffectRegion::from_rect(EffectRect::new(502, 302, 2, 2).unwrap());
        let legacy = plan_effect_execution_demand_with_policy(
            &graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Legacy,
        );
        let (regional, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
            &graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        );

        assert!(diagnostics.regional_fallback);
        assert_eq!(
            diagnostics.regional_fallback_reason.as_str(),
            "pass_lookup_failed"
        );
        assert!(regional.plan_stats().regional_fallback);
        assert_eq!(regional.instances, legacy.instances);
        assert_eq!(regional.passes, legacy.passes);
        assert_eq!(regional.execution_region, legacy.execution_region);
    }

    #[test]
    fn regional_solver_keeps_external_texture_sources_out_of_producer_lookup() {
        for external_source in [
            GraphTextureSource::PrecomputedBackdrop,
            GraphTextureSource::Static(crate::effects::StaticTextureId::new(9).unwrap()),
        ] {
            let mut graph = causal_blur_graph(&[EffectRect::new(100, 80, 320, 180).unwrap()]);
            let final_pass = graph
                .passes
                .iter()
                .find(|pass| {
                    matches!(
                        pass.kind,
                        RenderPassKind::Composite | RenderPassKind::OutputPostProcess
                    )
                })
                .unwrap();
            let final_pass_id = final_pass.id;
            let external_texture_id = final_pass.inputs[0];
            let producer_pass_id = graph
                .passes
                .iter()
                .find(|pass| pass.output == Some(external_texture_id))
                .unwrap()
                .id;
            graph
                .textures
                .iter_mut()
                .find(|texture| texture.id == external_texture_id)
                .unwrap()
                .source = external_source;
            let (demand, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
                &graph,
                &EffectRegion::from_rect(EffectRect::new(120, 100, 5, 5).unwrap()),
                false,
                false,
                EffectDemandPlannerPolicy::Regional,
            );

            assert!(!diagnostics.regional_fallback);
            assert!(!demand.pass_output_region(final_pass_id).unwrap().is_empty());
            assert!(demand.pass_output_region(producer_pass_id).is_none());
        }
    }

    #[test]
    fn fifteen_window_stress_fixture_reduces_localized_regional_work() {
        let (mut scene, registry) = synthesized_builtin_blur_scene(15);
        for (index, instance) in scene.instances.iter_mut().take(14).enumerate() {
            let rect =
                EffectRect::new(100 + i32::try_from(index).unwrap() * 70, 50, 90, 60).unwrap();
            instance.region = EffectRegion::from_rect(rect);
            instance.target_bounds = rect;
        }
        let last = scene.instances.last_mut().unwrap();
        let last_region = EffectRect::new(80, 40, 1300, 160).unwrap();
        last.region = EffectRegion::from_rect(last_region);
        last.target_bounds = last_region;
        let output_bounds = EffectRect::new(0, 0, 1500, 240).unwrap();
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &EffectRegion::empty(), output_bounds, &registry)
                .unwrap()
        else {
            panic!("15 synthesized blur instances must compile to an effect graph");
        };
        let repair = EffectRegion::from_rect(EffectRect::new(1320, 70, 4, 4).unwrap());
        let legacy = plan_effect_execution_demand_with_policy(
            &graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Legacy,
        );
        let (regional, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
            &graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        );

        assert!(!diagnostics.regional_fallback);
        assert!(regional.instances.len() <= legacy.instances.len());
        assert!(
            regional.plan_stats().pass_count_selected <= legacy.plan_stats().pass_count_selected
        );
        assert!(regional.instances.len() < legacy.instances.len());
        assert!(
            regional.plan_stats().pass_count_selected < legacy.plan_stats().pass_count_selected
        );
        println!(
            "planner_stress legacy_instances={} regional_instances={} legacy_passes={} regional_passes={}",
            legacy.instances.len(),
            regional.instances.len(),
            legacy.plan_stats().pass_count_selected,
            regional.plan_stats().pass_count_selected,
        );

        let full_repair = EffectRegion::from_rect(output_bounds);
        let legacy_full = plan_effect_execution_demand_with_policy(
            &graph,
            &full_repair,
            false,
            false,
            EffectDemandPlannerPolicy::Legacy,
        );
        let (regional_full, full_diagnostics) =
            plan_effect_execution_demand_with_policy_and_diagnostics(
                &graph,
                &full_repair,
                false,
                false,
                EffectDemandPlannerPolicy::Regional,
            );
        assert!(!full_diagnostics.regional_fallback);
        assert_eq!(regional_full.instances.len(), legacy_full.instances.len());
        assert_eq!(
            regional_full.plan_stats().pass_count_selected,
            legacy_full.plan_stats().pass_count_selected
        );
    }

    #[test]
    fn empty_repair_does_not_make_effects_live() {
        let (scene, registry) = separated_blur_scene();
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::empty(),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };

        let demand = plan_effect_execution_demand(&graph, &EffectRegion::empty(), false);
        assert!(demand.instances.is_empty());
        assert!(demand.execution_region.is_empty());
    }

    #[test]
    fn target_content_does_not_invent_backdrop_dependency() {
        let (backdrop_scene, mut registry) = blur_scene();
        let source = EffectNodeId::new(1).unwrap();
        let program = validate_effect_program(EffectProgram {
            id: EffectProgramId::new(2).unwrap(),
            nodes: vec![EffectNode::source(source, EffectSource::TargetContent)],
            output: source,
            working_space: EffectWorkingSpace::OutputEncodedSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        })
        .unwrap();
        registry.insert(program).unwrap();
        let mut backdrop = backdrop_scene.instances[0].clone();
        backdrop.region = EffectRegion::from_rect(EffectRect::new(100, 80, 20, 180).unwrap());
        backdrop.target_bounds = backdrop.region.bounding_rect().unwrap();
        let mut target = backdrop.clone();
        target.id = EffectInstanceId::new(2).unwrap();
        target.program = EffectProgramId::new(2).unwrap();
        target.anchor = EffectAnchor::OutputPostProcess;
        target.scene_order = EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess);
        target.region = EffectRegion::from_rect(EffectRect::new(130, 80, 20, 180).unwrap());
        target.target_bounds = target.region.bounding_rect().unwrap();
        let scene = ResolvedEffectScene::new(1, vec![backdrop, target]);
        let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
            &scene,
            &EffectRegion::empty(),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap() else {
            panic!("visible effects must compile to an effect graph");
        };

        assert!(graph.instances[1].dependencies.is_empty());
        let demand = plan_effect_execution_demand(
            &graph,
            &EffectRegion::from_rect(EffectRect::new(130, 80, 20, 180).unwrap()),
            false,
        );
        assert!(demand.contains(EffectInstanceId::new(2).unwrap()));
        assert!(!demand.contains(EffectInstanceId::new(1).unwrap()));
    }

    #[test]
    fn shared_compile_cache_reuses_exact_graph_and_preserves_owned_api() {
        let (scene, registry) = synthesized_builtin_blur_scene(2);
        let bounds = EffectRect::new(0, 0, 640, 480).unwrap();
        let damage = full_test_damage(bounds);
        let options = FrameExecutionCompileOptions {
            precomputed_window_blur: true,
            ..Default::default()
        };
        let compile = || {
            compile_shared_frame_execution_variants_with_options(
                &scene, &damage, bounds, &registry, options,
            )
            .unwrap()
        };
        let first = compile();
        let second = compile();
        assert!(Arc::ptr_eq(&first.exact, &second.exact));
        if let (Some(a), Some(b)) = (&first.precomputed, &second.precomputed) {
            assert!(Arc::ptr_eq(a, b));
        }
        let owned = compile_frame_execution_variants_with_options(
            &scene, &damage, bounds, &registry, options,
        )
        .unwrap();
        assert_eq!(owned, first.to_owned_variants());
        let changed = compile_shared_frame_execution_variants_with_options(
            &scene,
            &EffectRegion::from_rect(EffectRect::new(30, 40, 3, 4).unwrap()),
            bounds,
            &registry,
            options,
        )
        .unwrap();
        assert!(!Arc::ptr_eq(&first.exact, &changed.exact));
    }

    fn compile_terminal_fusion_variant(
        count: usize,
        bounds: EffectRect,
        enabled: bool,
    ) -> CompiledFrameGraph {
        let (scene, registry) = synthesized_builtin_blur_scene(count);
        let variants = compile_frame_execution_variants_with_options(
            &scene,
            &full_test_damage(bounds),
            bounds,
            &registry,
            FrameExecutionCompileOptions {
                precomputed_window_blur: false,
                terminal_kawase_fusion: enabled,
                checkpoint_dependency_pruning: false,
                shell_backdrop_static: false,
            },
        )
        .expect("terminal-fusion graph compiles");
        let FrameExecutionPlan::EffectGraph(graph) = variants.exact else {
            panic!("visible built-in blur compiles to a graph");
        };
        graph
    }

    #[test]
    fn terminal_local_stage_metadata_accepts_color_matrix_tint_noise_order() {
        let color_matrix = EffectNodeKind::ColorMatrix(ColorMatrixSpec::IDENTITY);
        let tint = EffectNodeKind::Tint(crate::effects::TintSpec::WHITE);
        let noise = EffectNodeKind::Noise(
            NoiseSpec::new(NoiseKind::Hash, 0.3).expect("finite Noise stage"),
        );

        assert!(valid_terminal_local_stage_chain(
            &color_matrix,
            &[tint, noise]
        ));
    }

    #[test]
    fn fifteen_builtin_blurs_elide_only_the_terminal_upsample_and_fragment() {
        let bounds = EffectRect::new(0, 0, 2_400, 600).unwrap();
        let off = compile_terminal_fusion_variant(15, bounds, false);
        let on = compile_terminal_fusion_variant(15, bounds, true);

        assert_eq!(off.stats.passes, 135);
        assert_eq!(
            off.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
                .count(),
            15
        );
        assert_eq!(
            off.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::DualKawaseDownsample)
                .count(),
            45
        );
        assert_eq!(
            off.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
                .count(),
            45
        );
        assert_eq!(
            off.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::Fragment)
                .count(),
            15
        );
        assert_eq!(
            off.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::Composite)
                .count(),
            15
        );
        assert_eq!(off.stats.terminal_blur_fusion_candidates, 15);
        assert_eq!(off.stats.terminal_blur_fusions, 0);
        assert_eq!(off.stats.terminal_blur_passes_elided, 0);

        assert_eq!(on.stats.passes, 105);
        assert_eq!(
            on.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
                .count(),
            15
        );
        assert_eq!(
            on.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::DualKawaseDownsample)
                .count(),
            45
        );
        assert_eq!(
            on.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
                .count(),
            30
        );
        assert_eq!(
            on.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::Fragment)
                .count(),
            0
        );
        assert_eq!(
            on.passes
                .iter()
                .filter(|pass| pass.kind == RenderPassKind::Composite)
                .count(),
            15
        );
        assert_eq!(on.stats.terminal_blur_fusion_candidates, 15);
        assert_eq!(on.stats.terminal_blur_fusions, 15);
        assert_eq!(on.stats.terminal_blur_passes_elided, 30);
        let live_intermediate_lifetimes = |graph: &CompiledFrameGraph| {
            graph
                .textures
                .iter()
                .filter(|texture| {
                    texture.source == GraphTextureSource::Intermediate
                        && texture.first_use.is_some()
                        && texture.last_use.is_some()
                })
                .count()
        };
        assert_eq!(live_intermediate_lifetimes(&off), 105);
        assert_eq!(live_intermediate_lifetimes(&on), 75);
        assert!(on.stats.peak_live_intermediates <= off.stats.peak_live_intermediates);
    }

    #[test]
    fn one_canonical_tail_keeps_composite_id_and_rewrites_its_input() {
        let bounds = EffectRect::new(0, 0, 300, 200).unwrap();
        let off = compile_terminal_fusion_variant(1, bounds, false);
        let on = compile_terminal_fusion_variant(1, bounds, true);
        let instance = EffectInstanceId::new(1).unwrap();
        let kinds = |graph: &CompiledFrameGraph| {
            graph
                .passes
                .iter()
                .filter(|pass| pass.instance == instance)
                .map(|pass| pass.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds(&off),
            [
                RenderPassKind::SceneCapture,
                RenderPassKind::DualKawaseDownsample,
                RenderPassKind::DualKawaseDownsample,
                RenderPassKind::DualKawaseDownsample,
                RenderPassKind::DualKawaseUpsample,
                RenderPassKind::DualKawaseUpsample,
                RenderPassKind::DualKawaseUpsample,
                RenderPassKind::Fragment,
                RenderPassKind::Composite,
            ]
        );
        assert_eq!(
            kinds(&on),
            [
                RenderPassKind::SceneCapture,
                RenderPassKind::DualKawaseDownsample,
                RenderPassKind::DualKawaseDownsample,
                RenderPassKind::DualKawaseDownsample,
                RenderPassKind::DualKawaseUpsample,
                RenderPassKind::DualKawaseUpsample,
                RenderPassKind::Composite,
            ]
        );
        let off_composite = off
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Composite)
            .unwrap();
        let on_composite = on
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Composite)
            .unwrap();
        assert_eq!(off_composite.id, on_composite.id);
        assert!(off_composite.terminal_kawase.is_none());
        assert!(on_composite.terminal_kawase.is_some());
        assert_eq!(on_composite.inputs.len(), 1);
        let retained_input = on_composite.inputs[0];
        let retained = on
            .textures
            .iter()
            .find(|texture| texture.id == retained_input)
            .unwrap();
        assert_eq!(retained.last_use, Some(on_composite.id));
        let removed_upsample_output = off
            .passes
            .iter()
            .rev()
            .find(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
            .and_then(|pass| pass.output)
            .unwrap();
        let removed_fragment_output = off
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Fragment)
            .and_then(|pass| pass.output)
            .unwrap();
        for removed in [removed_upsample_output, removed_fragment_output] {
            let dead = on
                .textures
                .iter()
                .find(|texture| texture.id == removed)
                .unwrap();
            assert_eq!((dead.first_use, dead.last_use), (None, None));
            assert!(
                on.passes
                    .iter()
                    .all(|pass| !pass.inputs.contains(&removed) && pass.output != Some(removed))
            );
        }
    }

    #[test]
    fn terminal_tail_optimizer_fails_closed_for_unsupported_or_mismatched_metadata() {
        fn candidate_builder() -> GraphBuilder {
            let graph =
                compile_terminal_fusion_variant(1, EffectRect::new(0, 0, 300, 200).unwrap(), false);
            GraphBuilder {
                passes: graph.passes,
                textures: graph.textures,
            }
        }

        fn indices(builder: &GraphBuilder) -> (usize, usize, usize) {
            let upsample = builder
                .passes
                .iter()
                .rposition(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
                .unwrap();
            let fragment = builder
                .passes
                .iter()
                .position(|pass| pass.kind == RenderPassKind::Fragment)
                .unwrap();
            let composite = builder
                .passes
                .iter()
                .position(|pass| pass.kind == RenderPassKind::Composite)
                .unwrap();
            (upsample, fragment, composite)
        }

        fn assert_rejected(
            mut builder: GraphBuilder,
            mutate: impl FnOnce(&mut GraphBuilder, usize, usize, usize),
        ) {
            let (upsample, fragment, composite) = indices(&builder);
            mutate(&mut builder, upsample, fragment, composite);
            assert!(
                terminal_kawase_tail_rewrite(&builder, upsample, fragment, composite).is_none()
            );
        }

        assert_rejected(candidate_builder(), |builder, _, fragment, _| {
            builder.passes[fragment].stage =
                Some(EffectNodeKind::CustomFragment(CustomFragmentSpec {
                    shader: ShaderModuleId::new(9_001).unwrap(),
                    declared_footprint: EffectFootprint::symmetric(1),
                    uniforms: Vec::new(),
                    auxiliary_inputs: Vec::new(),
                }));
        });
        assert_rejected(candidate_builder(), |builder, _, fragment, _| {
            builder.passes[fragment].stage = Some(EffectNodeKind::Blend(BlendSpec {
                mode: BlendMode::SourceOver,
                opacity: 1.0,
            }));
        });
        assert_rejected(candidate_builder(), |builder, _, fragment, _| {
            builder.passes[fragment].stage = Some(EffectNodeKind::Mask(MaskSpec {
                mode: MaskMode::Alpha,
            }));
        });
        assert_rejected(candidate_builder(), |builder, _, fragment, _| {
            let input = builder.passes[fragment].inputs[0];
            builder.passes[fragment].inputs.push(input);
        });
        assert_rejected(candidate_builder(), |builder, _, _, composite| {
            let input = builder.passes[composite].inputs[0];
            builder.passes[composite].inputs.push(input);
        });
        assert_rejected(candidate_builder(), |builder, _, _, composite| {
            builder.passes[composite].kind = RenderPassKind::OutputPostProcess;
        });
        assert_rejected(candidate_builder(), |builder, _, fragment, _| {
            builder.passes[fragment].instance = EffectInstanceId::new(2).unwrap();
        });
        assert_rejected(candidate_builder(), |builder, _, fragment, _| {
            builder.passes[fragment].anchor = EffectAnchor::AfterSurface(19);
        });
        assert_rejected(candidate_builder(), |builder, _, fragment, _| {
            builder.passes[fragment].anchor_scope = EffectAnchorScope::Surface;
        });
        assert_rejected(candidate_builder(), |builder, _, _, composite| {
            builder.passes[composite].visual_group = Some(VisualGroupId::new(99).unwrap());
        });
        assert_rejected(candidate_builder(), |builder, upsample, _, _| {
            let retained = builder.passes[upsample].inputs[0];
            builder.textures[usize::from(retained.get() - 1)].domain =
                EffectRect::new(1, 0, 300, 200).unwrap();
        });
        assert_rejected(candidate_builder(), |builder, upsample, _, _| {
            let output = builder.passes[upsample].output.unwrap();
            builder.textures[usize::from(output.get() - 1)].working_space =
                EffectWorkingSpace::OutputEncodedSrgb;
        });
        assert_rejected(candidate_builder(), |builder, _, fragment, _| {
            builder.passes[fragment].color_conversion = EffectColorConversion::EncodeLinearToSrgb;
        });
        assert_rejected(candidate_builder(), |builder, upsample, _, _| {
            builder.passes[upsample].blur_radius = None;
        });
        assert_rejected(candidate_builder(), |builder, upsample, _, _| {
            builder.passes[upsample].blur_radius = Some(f32::NAN);
        });
        assert_rejected(candidate_builder(), |builder, upsample, _, _| {
            let output = builder.passes[upsample].output.unwrap();
            let mut extra_consumer = builder.passes[upsample].clone();
            extra_consumer.inputs = vec![output];
            builder.passes.push(extra_consumer);
        });
        assert_rejected(candidate_builder(), |builder, _, fragment, _| {
            let output = builder.passes[fragment].output.unwrap();
            let mut extra_consumer = builder.passes[fragment].clone();
            extra_consumer.inputs = vec![output];
            builder.passes.push(extra_consumer);
        });
        assert_rejected(candidate_builder(), |builder, upsample, fragment, _| {
            let retained = builder.passes[upsample].inputs[0];
            let output = builder.passes[upsample].output.unwrap();
            builder.passes[fragment].inputs[0] = retained;
            assert_ne!(retained, output);
        });

        let mut coverage_builder = candidate_builder();
        let (upsample, fragment, composite) = indices(&coverage_builder);
        coverage_builder.passes[composite].coverage = Some(EffectCoverage {
            opacity: 1.0,
            rounded_rect: Some(EffectCoverageRoundedRect {
                x: 2.0,
                y: 3.0,
                width: 180.0,
                height: 120.0,
                radius: 9.0,
            }),
            triangle: None,
        });
        let coverage = coverage_builder.passes[composite].coverage.clone();
        let rewrite =
            terminal_kawase_tail_rewrite(&coverage_builder, upsample, fragment, composite)
                .expect("final Composite coverage stays eligible");
        assert_eq!(coverage_builder.passes[composite].coverage, coverage);
        assert_eq!(rewrite.composite_index, composite);
    }

    #[test]
    fn fused_composite_input_region_matches_the_virtual_legacy_tail() {
        let output_bounds = EffectRect::new(0, 0, 1_200, 900).unwrap();
        for (domain, repairs) in [
            (
                EffectRect::new(101, 77, 80, 60).unwrap(),
                vec![
                    EffectRect::new(138, 104, 4, 4).unwrap(),
                    EffectRect::new(101, 77, 3, 3).unwrap(),
                    EffectRect::new(178, 77, 3, 3).unwrap(),
                    EffectRect::new(101, 134, 3, 3).unwrap(),
                    EffectRect::new(178, 134, 3, 3).unwrap(),
                    EffectRect::new(139, 77, 4, 3).unwrap(),
                    EffectRect::new(139, 134, 4, 3).unwrap(),
                    EffectRect::new(101, 105, 3, 4).unwrap(),
                    EffectRect::new(178, 105, 3, 4).unwrap(),
                ],
            ),
            (
                EffectRect::new(607, 403, 83, 61).unwrap(),
                vec![
                    EffectRect::new(647, 430, 4, 4).unwrap(),
                    EffectRect::new(607, 403, 3, 3).unwrap(),
                    EffectRect::new(687, 403, 3, 3).unwrap(),
                    EffectRect::new(607, 461, 3, 3).unwrap(),
                    EffectRect::new(687, 461, 3, 3).unwrap(),
                    EffectRect::new(648, 403, 4, 3).unwrap(),
                    EffectRect::new(648, 461, 4, 3).unwrap(),
                    EffectRect::new(607, 431, 3, 4).unwrap(),
                    EffectRect::new(687, 431, 3, 4).unwrap(),
                ],
            ),
        ] {
            let mut scene = synthesized_builtin_blur_scene(1).0;
            scene.instances[0].region = EffectRegion::from_rect(domain);
            scene.instances[0].target_bounds = domain;
            let registry = EffectRegistry::with_builtin_background_blur();
            let source_damage = EffectRegion::empty();
            let options = |enabled| FrameExecutionCompileOptions {
                precomputed_window_blur: false,
                terminal_kawase_fusion: enabled,
                checkpoint_dependency_pruning: false,
                shell_backdrop_static: false,
            };
            let off = compile_frame_execution_variants_with_options(
                &scene,
                &source_damage,
                output_bounds,
                &registry,
                options(false),
            )
            .unwrap();
            let on = compile_frame_execution_variants_with_options(
                &scene,
                &source_damage,
                output_bounds,
                &registry,
                options(true),
            )
            .unwrap();
            let FrameExecutionPlan::EffectGraph(off) = off.exact else {
                panic!("legacy graph exists");
            };
            let FrameExecutionPlan::EffectGraph(on) = on.exact else {
                panic!("fused graph exists");
            };
            let final_composite = off
                .passes
                .iter()
                .find(|pass| pass.kind == RenderPassKind::Composite)
                .unwrap();
            let legacy_fragment = off
                .passes
                .iter()
                .find(|pass| pass.kind == RenderPassKind::Fragment)
                .unwrap();
            let final_upsample = off
                .passes
                .iter()
                .rev()
                .find(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
                .unwrap();
            let output_plan = off
                .textures
                .iter()
                .find(|texture| texture.source == GraphTextureSource::Output)
                .unwrap();
            let fragment_output = off
                .textures
                .iter()
                .find(|texture| texture.id == legacy_fragment.output.unwrap())
                .unwrap();
            let upsample_output = off
                .textures
                .iter()
                .find(|texture| texture.id == final_upsample.output.unwrap())
                .unwrap();
            let retained_input = off
                .textures
                .iter()
                .find(|texture| texture.id == final_upsample.inputs[0])
                .unwrap();
            let fused_composite = on
                .passes
                .iter()
                .find(|pass| pass.kind == RenderPassKind::Composite)
                .unwrap();
            let fused_input = on
                .textures
                .iter()
                .find(|texture| texture.id == fused_composite.inputs[0])
                .unwrap();
            let fused_output = on
                .textures
                .iter()
                .find(|texture| texture.source == GraphTextureSource::Output)
                .unwrap();

            let mut demands = repairs
                .iter()
                .map(|repair| EffectRegion::from_rect(*repair))
                .collect::<Vec<_>>();
            demands.push(
                EffectRegion::from_rect(repairs[0]).union(&EffectRegion::from_rect(repairs[4])),
            );
            for demand in demands {
                let composite_input =
                    required_input_region(final_composite, &demand, output_plan, fragment_output)
                        .unwrap();
                let fragment_input = required_input_region(
                    legacy_fragment,
                    &composite_input,
                    fragment_output,
                    upsample_output,
                )
                .unwrap();
                let legacy_required = required_input_region(
                    final_upsample,
                    &fragment_input,
                    upsample_output,
                    retained_input,
                )
                .unwrap();
                let fused_required =
                    required_input_region(fused_composite, &demand, fused_output, fused_input)
                        .unwrap();
                // The former "single logical radius must not replace the chain"
                // guard assumed the old 2 + 8 * blur radius. At the half-texel
                // radius the single-radius mapping can coincide with the legacy
                // chain for this demand, so only the equality invariant is kept.
                assert_eq!(
                    fused_required, legacy_required,
                    "fused footprint differs for domain {domain:?}, demand {demand:?}"
                );
                for policy in [
                    EffectDemandPlannerPolicy::Legacy,
                    EffectDemandPlannerPolicy::Regional,
                ] {
                    let planned = plan_effect_execution_demand_with_policy(
                        &on, &demand, false, false, policy,
                    );
                    let demanded_composite = planned
                        .pass_output_region(fused_composite.id)
                        .expect("both planners demand the final Composite");
                    let required = required_input_region(
                        fused_composite,
                        demanded_composite,
                        fused_output,
                        fused_input,
                    )
                    .expect("fused Composite maps its required input");
                    let producer = on
                        .passes
                        .iter()
                        .find(|pass| pass.output == Some(fused_input.id))
                        .expect("retained half-resolution texture has a producer");
                    let produced = planned
                        .pass_output_region(producer.id)
                        .expect("both planners demand the retained texture producer");
                    assert!(
                        required.subtract(produced).is_empty(),
                        "{policy:?} planner under-selected the fused input for {domain:?} / {demand:?}"
                    );
                }
            }
        }
    }
}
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
            assert!((1.5..=4.0).contains(&radius));
        }
    }
}
