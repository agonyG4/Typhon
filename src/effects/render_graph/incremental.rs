//! Damage-only graph recompilation. The caller proves exact equality of
//! scene, registry, output bounds and compile options before entering here.
//! Preserve the fully optimized graph and patch only frame-varying fields.
use super::*;

pub(super) fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_INCREMENTAL_GRAPH_COMPILE").as_deref()
            != Some(std::ffi::OsStr::new("0"))
    })
}

pub(super) fn refresh_variants(
    previous: &SharedFrameExecutionVariants,
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
    options: FrameExecutionCompileOptions,
) -> Option<SharedFrameExecutionVariants> {
    let exact = match previous.exact.as_ref() {
        FrameExecutionPlan::LegacyScene => Arc::clone(&previous.exact),
        FrameExecutionPlan::EffectGraph(graph) => {
            Arc::new(FrameExecutionPlan::EffectGraph(refresh_graph(
                graph,
                scene,
                source_damage,
                output_bounds,
                registry,
                None,
                options,
            )?))
        }
    };
    let precomputed = match previous.precomputed.as_deref() {
        None => None,
        Some(FrameExecutionPlan::LegacyScene) => return None,
        Some(FrameExecutionPlan::EffectGraph(graph)) => {
            Some(Arc::new(FrameExecutionPlan::EffectGraph(refresh_graph(
                graph,
                scene,
                source_damage,
                output_bounds,
                registry,
                Some(previous.precomputed_backdrop.as_deref()?),
                options,
            )?)))
        }
    };
    // Eligibility, precomputed build layout and checkpoint pruning derive
    // from scene geometry, topology and sampling support, not frame damage.
    Some(SharedFrameExecutionVariants {
        exact,
        precomputed,
        precomputed_backdrop: previous.precomputed_backdrop.clone(),
        eligible_instances: previous.eligible_instances,
        checkpoint_dependency_pruning: Arc::clone(&previous.checkpoint_dependency_pruning),
    })
}

/// NormalizeInput currently carries no lowering-step identity. If candidate
/// local stages disagree on the radius, the original compiler must determine
/// the exact consuming footprint. Do not guess based on previous damage.
fn uniform_normalize_radius(program: &ValidatedEffectProgram) -> Option<(u32, u32)> {
    let mut radius = None;
    for step in &program.lowering.steps {
        let node = program.program.nodes.get(step.node_index)?;
        if matches!(
            node.kind,
            EffectNodeKind::Source(_) | EffectNodeKind::DualKawaseBlur(_)
        ) {
            continue;
        }
        let current = (
            step.stage_footprint.sample_radius_x,
            step.stage_footprint.sample_radius_y,
        );
        if radius.is_some_and(|previous| previous != current) {
            return None;
        }
        radius = Some(current);
    }
    radius
}

fn refresh_graph(
    previous: &CompiledFrameGraph,
    scene: &ResolvedEffectScene,
    source_damage: &EffectRegion,
    output_bounds: EffectRect,
    registry: &EffectRegistry,
    precomputed: Option<&CompiledPrecomputedBackdropPlan>,
    options: FrameExecutionCompileOptions,
) -> Option<CompiledFrameGraph> {
    let mut graph = previous.clone();
    let mut final_damage = source_damage.clone();
    let mut clip_fallbacks = 0usize;
    let mut pass_position = 0;
    let mut instances = scene
        .instances
        .iter()
        .filter(|instance| !instance.region.is_empty());
    for instance in &graph.instances {
        let resolved = instances.next()?;
        if instance.id != resolved.id {
            return None;
        }
        let program = registry.get(resolved.program)?;
        let (mut output_damage, mut clip_fallback) = super::super::damage::graph_output_damage(
            program.aggregate_footprint,
            source_damage,
            output_bounds,
            &instance.output_influence_region,
        );
        if precomputed_shell_blur_instance(resolved)
            && precomputed.is_some_and(|plan| {
                plan.consumers
                    .iter()
                    .any(|consumer| consumer.instance == instance.id)
            })
        {
            output_damage = if options.shell_backdrop_static {
                source_damage.intersect(&instance.output_influence_region)
            } else {
                instance.output_influence_region.clone()
            };
            clip_fallback = None;
        }
        clip_fallbacks += usize::from(clip_fallback.is_some());
        final_damage = final_damage.union(&output_damage);

        let mut final_count = 0;
        let mut normalize_radius = None;
        // Full lowering emits contiguous passes for each instance. Fusion
        // never moves a pass across instance boundaries.
        while let Some(pass) = graph.passes.get_mut(pass_position) {
            if pass.instance != instance.id {
                break;
            }
            match pass.kind {
                RenderPassKind::SceneCapture
                | RenderPassKind::SurfaceCapture
                | RenderPassKind::DualKawaseDownsample
                | RenderPassKind::GaussianDownsample
                | RenderPassKind::GaussianHorizontal => {
                    // Their damage is the static capture region.
                    debug_assert_eq!(pass.damage, instance.capture_region);
                }
                RenderPassKind::NormalizeInput => {
                    let radius = match normalize_radius {
                        Some(radius) => radius,
                        None => {
                            let radius = uniform_normalize_radius(program)?;
                            normalize_radius = Some(radius);
                            radius
                        }
                    };
                    let id = pass.output?;
                    // The compiler assigns dense texture IDs and preserves
                    // texture slots even after fusion.
                    let texture = graph.textures.get(usize::from(id.get() - 1))?;
                    if texture.id != id {
                        return None;
                    }
                    pass.damage =
                        output_damage.expand_clamped_xy(radius.0, radius.1, texture.domain);
                }
                RenderPassKind::DualKawaseUpsample
                | RenderPassKind::GaussianVertical
                | RenderPassKind::Fragment
                | RenderPassKind::Blend
                | RenderPassKind::Mask => {
                    if pass.damage != output_damage {
                        pass.damage.clone_from(&output_damage);
                    }
                }
                RenderPassKind::Composite | RenderPassKind::OutputPostProcess => {
                    final_count += 1;
                    if pass.damage != output_damage {
                        pass.damage.clone_from(&output_damage);
                    }
                    pass.visible_clip_fallback = clip_fallback
                        .map(|fallback| (fallback.input_rect_count, fallback.clip_rect_count));
                }
            }
            pass_position += 1;
        }
        // Repeated instance IDs or malformed pass grouping cannot be safely
        // refreshed. Retain the existing compiler behavior on those inputs.
        if final_count != 1 {
            return None;
        }
    }
    if instances.next().is_some() || pass_position != graph.passes.len() {
        return None;
    }
    graph.final_damage = final_damage;
    graph.stats.region_representation_overflows = clip_fallbacks;
    graph.stats.visible_clip_fallbacks = clip_fallbacks;
    Some(graph)
}
