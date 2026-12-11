use std::sync::{
    OnceLock,
    atomic::{AtomicU8, Ordering},
};

use super::{
    CompiledFrameGraph, EffectDemandPlanStats, EffectPassExecutionDemand, EffectRegion,
    EffectVisibleClipFallback, GraphMetadataIndex, GraphTextureSource, PreparedGraphTopology,
    RenderPassKind, required_input_region,
};

pub const EFFECT_DEMAND_PLANNER_ENV: &str = "TYPHON_EFFECT_DEMAND_PLANNER";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EffectDemandPlannerPolicy {
    #[default]
    Legacy,
    Regional,
}

impl EffectDemandPlannerPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Regional => "regional",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParsedEffectDemandPlannerPolicy {
    pub policy: EffectDemandPlannerPolicy,
    pub unknown_value: bool,
}

pub fn parse_effect_demand_planner_policy(value: Option<&str>) -> ParsedEffectDemandPlannerPolicy {
    let Some(value) = value.map(str::trim) else {
        return ParsedEffectDemandPlannerPolicy {
            policy: EffectDemandPlannerPolicy::Legacy,
            unknown_value: false,
        };
    };

    let policy = if value.eq_ignore_ascii_case("legacy") {
        Some(EffectDemandPlannerPolicy::Legacy)
    } else if value.eq_ignore_ascii_case("regional") {
        Some(EffectDemandPlannerPolicy::Regional)
    } else {
        None
    };
    ParsedEffectDemandPlannerPolicy {
        policy: policy.unwrap_or_default(),
        unknown_value: policy.is_none(),
    }
}

const PLANNER_OVERRIDE_UNSET: u8 = 0;
const PLANNER_OVERRIDE_LEGACY: u8 = 1;
const PLANNER_OVERRIDE_REGIONAL: u8 = 2;

static PLANNER_OVERRIDE: AtomicU8 = AtomicU8::new(PLANNER_OVERRIDE_UNSET);

/// Runtime override of the demand planner (`astreactl effects planner`),
/// taking precedence over `TYPHON_EFFECT_DEMAND_PLANNER` for later frames.
pub fn set_effect_demand_planner_policy(policy: EffectDemandPlannerPolicy) {
    let value = match policy {
        EffectDemandPlannerPolicy::Legacy => PLANNER_OVERRIDE_LEGACY,
        EffectDemandPlannerPolicy::Regional => PLANNER_OVERRIDE_REGIONAL,
    };
    PLANNER_OVERRIDE.store(value, Ordering::Relaxed);
}

/// Explicit planner choices retain priority. The qualified startup profile
/// defaults to Regional; off and unknown profiles retain Legacy.
fn startup_demand_planner_policy(
    value: Option<&str>,
    profile: Option<&str>,
    native_default: bool,
) -> ParsedEffectDemandPlannerPolicy {
    if value.is_none()
        && match profile {
            None => native_default,
            Some("qualified") => true,
            _ => false,
        }
    {
        return ParsedEffectDemandPlannerPolicy {
            policy: EffectDemandPlannerPolicy::Regional,
            unknown_value: false,
        };
    }
    parse_effect_demand_planner_policy(value)
}

pub fn configured_effect_demand_planner_policy() -> EffectDemandPlannerPolicy {
    static POLICY: OnceLock<EffectDemandPlannerPolicy> = OnceLock::new();
    static WARNED_UNKNOWN: OnceLock<()> = OnceLock::new();

    match PLANNER_OVERRIDE.load(Ordering::Relaxed) {
        PLANNER_OVERRIDE_LEGACY => return EffectDemandPlannerPolicy::Legacy,
        PLANNER_OVERRIDE_REGIONAL => return EffectDemandPlannerPolicy::Regional,
        _ => {}
    }
    *POLICY.get_or_init(|| {
        let value = std::env::var(EFFECT_DEMAND_PLANNER_ENV).ok();
        let profile = std::env::var("TYPHON_EFFECT_PROFILE").ok();
        let parsed =
            startup_demand_planner_policy(value.as_deref(), profile.as_deref(), !cfg!(test));
        if parsed.unknown_value {
            WARNED_UNKNOWN.get_or_init(|| {
                eprintln!(
                    "warning: unknown {EFFECT_DEMAND_PLANNER_ENV} value; using legacy planner"
                );
            });
        }
        parsed.policy
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EffectDemandRegionalFallbackReason {
    #[default]
    None,
    CallerConservativeFull,
    RepairRegionUnrepresentable,
    GraphMetadataIncomplete,
    FinalPassMissing,
    PassLookupFailed,
    TextureLookupFailed,
    TextureProducerAmbiguous,
    DependencyOrderingInvalid,
    RequiredInputRegionUnavailable,
    RegionOutsideDomain,
}

impl EffectDemandRegionalFallbackReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::CallerConservativeFull => "caller_conservative_full",
            Self::RepairRegionUnrepresentable => "repair_region_unrepresentable",
            Self::GraphMetadataIncomplete => "graph_metadata_incomplete",
            Self::FinalPassMissing => "final_pass_missing",
            Self::PassLookupFailed => "pass_lookup_failed",
            Self::TextureLookupFailed => "texture_lookup_failed",
            Self::TextureProducerAmbiguous => "texture_producer_ambiguous",
            Self::DependencyOrderingInvalid => "dependency_ordering_invalid",
            Self::RequiredInputRegionUnavailable => "required_input_region_unavailable",
            Self::RegionOutsideDomain => "region_outside_domain",
        }
    }
}

/// Dense, validated dependency program. Only structural positions are
/// retained: geometry and sampling parameters remain frame-local.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RegionalEdge {
    Texture { producer: usize, input: usize },
    Checkpoint { producer: usize, instance: usize },
}

pub(crate) struct RegionalTopology {
    pub(crate) final_pass_indices: std::rc::Rc<[usize]>,
    outputs: Vec<usize>,
    edge_offsets: Vec<usize>,
    edges: Vec<RegionalEdge>,
    dependency_edge_count: usize,
}

impl RegionalTopology {
    fn edges_for(&self, pass: usize) -> &[RegionalEdge] {
        &self.edges[self.edge_offsets[pass]..self.edge_offsets[pass + 1]]
    }
}

pub(crate) struct RegionalEffectDemandPlan {
    pub(crate) presentation_output_regions: Vec<EffectRegion>,
    pub(crate) pass_regions: Vec<EffectRegion>,
    pub(crate) final_pass_indices: std::rc::Rc<[usize]>,
    pub(crate) passes: Vec<EffectPassExecutionDemand>,
    pub(crate) execution_region: EffectRegion,
    pub(crate) visible_clip_fallbacks: Vec<EffectVisibleClipFallback>,
    pub(crate) plan_stats: EffectDemandPlanStats,
}

pub(crate) fn plan_regional_effect_demand(
    graph: &CompiledFrameGraph,
    topology: &PreparedGraphTopology,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
    full_kawase: bool,
) -> Result<RegionalEffectDemandPlan, EffectDemandRegionalFallbackReason> {
    if caller_conservative_full {
        return Err(EffectDemandRegionalFallbackReason::CallerConservativeFull);
    }
    if !repair_region.is_empty() && repair_region.bounding_rect().is_none() {
        return Err(EffectDemandRegionalFallbackReason::RepairRegionUnrepresentable);
    }
    let program = topology.regional_topology(graph)?;
    let final_pass_indices = &program.final_pass_indices;
    let mut presentation_output_regions = vec![EffectRegion::empty(); graph.instances.len()];
    let mut pass_regions = vec![EffectRegion::empty(); graph.passes.len()];
    let mut visible_clip_fallbacks = Vec::new();
    let mut max_instance_region_rect_count = 0;
    let mut region_representation_overflows = graph.stats.region_representation_overflows;
    let mut visible_clip_fallback_count = graph.stats.visible_clip_fallbacks;
    let mut work_region_bbox_coalesces = graph.stats.work_region_bbox_coalesces;

    for (instance_index, instance) in graph.instances.iter().enumerate() {
        let direct_result =
            repair_region.intersect_bounded_within_result(&instance.output_influence_region);
        if direct_result.overflowed {
            region_representation_overflows = region_representation_overflows.saturating_add(1);
            visible_clip_fallback_count = visible_clip_fallback_count.saturating_add(1);
            visible_clip_fallbacks.push(EffectVisibleClipFallback {
                instance: instance.id,
                pass: None,
                input_rect_count: direct_result.input_rect_count,
                clip_rect_count: direct_result.clip_rect_count,
            });
        }
        let direct = direct_result.region;
        if direct.is_empty() {
            continue;
        }
        max_instance_region_rect_count = max_instance_region_rect_count.max(direct.rects().len());
        presentation_output_regions[instance_index] = direct.clone();

        let final_pass_index = final_pass_indices[instance_index];
        let final_pass = &graph.passes[final_pass_index];
        let final_output = &graph.textures[program.outputs[final_pass_index]];
        if !region_is_within_domain(&direct, final_output.domain) {
            return Err(EffectDemandRegionalFallbackReason::RegionOutsideDomain);
        }
        let seed_candidate = final_pass.damage.union(&direct);
        let seed_result =
            seed_candidate.intersect_bounded_within_result(&instance.output_influence_region);
        if seed_result.overflowed {
            region_representation_overflows = region_representation_overflows.saturating_add(1);
            visible_clip_fallback_count = visible_clip_fallback_count.saturating_add(1);
            visible_clip_fallbacks.push(EffectVisibleClipFallback {
                instance: instance.id,
                pass: Some(final_pass.id),
                input_rect_count: seed_result.input_rect_count,
                clip_rect_count: seed_result.clip_rect_count,
            });
        }
        if !region_is_within_domain(&seed_result.region, final_output.domain) {
            return Err(EffectDemandRegionalFallbackReason::RegionOutsideDomain);
        }
        let seed = seed_result.region;
        union_pass_region(
            &mut pass_regions,
            final_pass_index,
            &seed,
            final_output.domain,
            &mut work_region_bbox_coalesces,
        )?;
    }

    let mut causal_dependency_edges_considered = 0usize;
    let mut causal_dependency_propagations = 0usize;
    let mut causal_dependency_pruned_empty = 0usize;
    let mut pass_dependency_propagations = 0usize;

    // Checkpoint edges point from a later SceneCapture pass to an earlier
    // effect's final pass. Reverse graph order therefore processes each
    // dependency only after all of its later consumers have contributed.
    for pass_index in (0..graph.passes.len()).rev() {
        if pass_regions[pass_index].is_empty() {
            continue;
        }
        let pass = &graph.passes[pass_index];
        let output = &graph.textures[program.outputs[pass_index]];

        if full_kawase
            && matches!(
                pass.kind,
                RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
            )
        {
            let full = EffectRegion::from_rect(output.domain);
            if !region_is_within_domain(&full, output.domain) {
                return Err(EffectDemandRegionalFallbackReason::RegionOutsideDomain);
            }
            pass_regions[pass_index] = full;
        }

        for edge in program.edges_for(pass_index) {
            let (producer_index, input_index) = match *edge {
                RegionalEdge::Checkpoint { producer, instance } => {
                    causal_dependency_edges_considered =
                        causal_dependency_edges_considered.saturating_add(1);
                    let dependency_instance = &graph.instances[instance];
                    let required_result = pass_regions[pass_index].intersect_bounded_within_result(
                        &dependency_instance.output_influence_region,
                    );
                    if required_result.overflowed {
                        region_representation_overflows =
                            region_representation_overflows.saturating_add(1);
                        visible_clip_fallback_count = visible_clip_fallback_count.saturating_add(1);
                        visible_clip_fallbacks.push(EffectVisibleClipFallback {
                            instance: dependency_instance.id,
                            pass: Some(graph.passes[producer].id),
                            input_rect_count: required_result.input_rect_count,
                            clip_rect_count: required_result.clip_rect_count,
                        });
                    }
                    if required_result.region.is_empty() {
                        causal_dependency_pruned_empty =
                            causal_dependency_pruned_empty.saturating_add(1);
                        continue;
                    }
                    union_pass_region(
                        &mut pass_regions,
                        producer,
                        &required_result.region,
                        graph.textures[program.outputs[producer]].domain,
                        &mut work_region_bbox_coalesces,
                    )?;
                    causal_dependency_propagations =
                        causal_dependency_propagations.saturating_add(1);
                    continue;
                }
                RegionalEdge::Texture { producer, input } => (producer, input),
            };
            let input = &graph.textures[input_index];
            let Some(required) =
                required_input_region(pass, &pass_regions[pass_index], output, input)
            else {
                return Err(EffectDemandRegionalFallbackReason::RequiredInputRegionUnavailable);
            };
            if required.is_empty() {
                continue;
            }
            pass_dependency_propagations = pass_dependency_propagations.saturating_add(1);
            union_pass_region(
                &mut pass_regions,
                producer_index,
                &required,
                input.domain,
                &mut work_region_bbox_coalesces,
            )?;
        }
    }

    let mut execution_region = EffectRegion::empty();
    let mut max_pass_region_rect_count = 0;
    let mut full_domain_pass_count: usize = 0;
    let mut passes = Vec::new();
    for (pass_index, pass) in graph.passes.iter().enumerate() {
        let region = &pass_regions[pass_index];
        if region.is_empty() {
            continue;
        }
        max_pass_region_rect_count = max_pass_region_rect_count.max(region.rects().len());
        if super::render_graph::full_region_is_demanded(
            region,
            graph.textures[program.outputs[pass_index]].domain,
        ) {
            full_domain_pass_count += 1;
        }
        let (next, coalesced) = execution_region.union_with_diagnostics(region);
        execution_region = next;
        if coalesced {
            work_region_bbox_coalesces = work_region_bbox_coalesces.saturating_add(1);
        }
        passes.push(EffectPassExecutionDemand {
            id: pass.id,
            output_region: region.clone(),
        });
    }
    for final_pass_index in final_pass_indices.iter() {
        max_instance_region_rect_count =
            max_instance_region_rect_count.max(pass_regions[*final_pass_index].rects().len());
    }

    let plan_stats = EffectDemandPlanStats {
        repair_rect_count: repair_region.rects().len(),
        dependency_edge_count: program.dependency_edge_count,
        dependency_propagations: causal_dependency_propagations,
        causal_dependency_edges_considered,
        causal_dependency_propagations,
        causal_dependency_pruned_empty,
        max_instance_region_rect_count,
        region_representation_overflows,
        visible_clip_fallbacks: visible_clip_fallback_count,
        work_region_bbox_coalesces,
        pass_dependency_propagations,
        max_pass_region_rect_count,
        pass_count_selected: passes.len(),
        full_domain_pass_count,
        partial_pass_count: passes.len() - full_domain_pass_count,
        ..EffectDemandPlanStats::default()
    };

    Ok(RegionalEffectDemandPlan {
        presentation_output_regions,
        pass_regions,
        final_pass_indices: std::rc::Rc::clone(final_pass_indices),
        passes,
        execution_region,
        visible_clip_fallbacks,
        plan_stats,
    })
}

pub(crate) fn prepare_regional_graph(
    graph: &CompiledFrameGraph,
    metadata: &GraphMetadataIndex,
    producers: &[super::render_graph::TextureProducer],
) -> Result<RegionalTopology, EffectDemandRegionalFallbackReason> {
    if metadata.passes.has_duplicates() {
        return Err(EffectDemandRegionalFallbackReason::PassLookupFailed);
    }
    if metadata.textures.has_duplicates() {
        return Err(EffectDemandRegionalFallbackReason::TextureLookupFailed);
    }

    let mut final_pass_indices = vec![None; graph.instances.len()];
    let mut outputs = Vec::with_capacity(graph.passes.len());
    let mut edge_offsets = Vec::with_capacity(graph.passes.len() + 1);
    let mut edges = Vec::new();
    let mut checkpoint_seen = None;
    let mut declared_dependencies = None;
    for (pass_index, pass) in graph.passes.iter().enumerate() {
        edge_offsets.push(edges.len());
        let instance_index = metadata
            .instances
            .unique(pass.instance)
            .ok_or(EffectDemandRegionalFallbackReason::GraphMetadataIncomplete)?;
        if matches!(
            pass.kind,
            RenderPassKind::Composite | RenderPassKind::OutputPostProcess
        ) {
            if final_pass_indices[instance_index]
                .replace(pass_index)
                .is_some()
            {
                return Err(EffectDemandRegionalFallbackReason::FinalPassMissing);
            }
        }
        outputs.push(
            pass.output
                .and_then(|id| metadata.textures.unique(id))
                .ok_or(EffectDemandRegionalFallbackReason::TextureLookupFailed)?,
        );
        if matches!(
            pass.kind,
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
        ) && !pass.inputs.is_empty()
        {
            return Err(EffectDemandRegionalFallbackReason::GraphMetadataIncomplete);
        }
        let mut seen_producers = smallvec::SmallVec::<[usize; 4]>::new();
        for input_id in &pass.inputs {
            let input_index = metadata
                .textures
                .unique(*input_id)
                .ok_or(EffectDemandRegionalFallbackReason::TextureLookupFailed)?;
            let input = &graph.textures[input_index];
            if matches!(
                input.source,
                GraphTextureSource::PrecomputedBackdrop | GraphTextureSource::Static(_)
            ) {
                continue;
            }
            let producer = producers
                .get(input_index)
                .copied()
                .ok_or(EffectDemandRegionalFallbackReason::TextureProducerAmbiguous)?;
            if !producer.valid {
                return Err(EffectDemandRegionalFallbackReason::TextureProducerAmbiguous);
            }
            let producer_index = producer
                .pass_index
                .ok_or(EffectDemandRegionalFallbackReason::TextureProducerAmbiguous)?;
            if producer_index >= pass_index
                || graph.passes[producer_index].instance != pass.instance
            {
                return Err(EffectDemandRegionalFallbackReason::DependencyOrderingInvalid);
            }
            if !seen_producers.contains(&producer_index) {
                seen_producers.push(producer_index);
                edges.push(RegionalEdge::Texture {
                    producer: producer_index,
                    input: input_index,
                });
            }
        }
        if pass.kind != RenderPassKind::SceneCapture && !pass.checkpoint_dependencies.is_empty() {
            return Err(EffectDemandRegionalFallbackReason::GraphMetadataIncomplete);
        }
        if pass.checkpoint_dependencies.is_empty() {
            continue;
        }
        let checkpoint_seen =
            checkpoint_seen.get_or_insert_with(|| vec![usize::MAX; graph.passes.len()]);
        let declared_dependencies =
            declared_dependencies.get_or_insert_with(|| vec![usize::MAX; graph.instances.len()]);
        // Stamp the declared instance edges once per capture instead of
        // searching the full dependency list for every checkpoint pass.
        // Preflight already checked uniqueness and topological ordering.
        for dependency in &graph.instances[instance_index].dependencies {
            let position = metadata
                .instances
                .unique(*dependency)
                .ok_or(EffectDemandRegionalFallbackReason::GraphMetadataIncomplete)?;
            declared_dependencies[position] = pass_index;
        }
        for dependency_pass_id in &pass.checkpoint_dependencies {
            let dependency_pass_index = metadata
                .passes
                .unique(*dependency_pass_id)
                .ok_or(EffectDemandRegionalFallbackReason::PassLookupFailed)?;
            if checkpoint_seen[dependency_pass_index] == pass_index {
                return Err(EffectDemandRegionalFallbackReason::GraphMetadataIncomplete);
            }
            checkpoint_seen[dependency_pass_index] = pass_index;
            if dependency_pass_index >= pass_index {
                return Err(EffectDemandRegionalFallbackReason::DependencyOrderingInvalid);
            }
            let dependency_instance_index = metadata
                .instances
                .unique(graph.passes[dependency_pass_index].instance)
                .ok_or(EffectDemandRegionalFallbackReason::GraphMetadataIncomplete)?;
            if !matches!(
                graph.passes[dependency_pass_index].kind,
                RenderPassKind::Composite | RenderPassKind::OutputPostProcess
            ) || declared_dependencies[dependency_instance_index] != pass_index
            {
                return Err(EffectDemandRegionalFallbackReason::DependencyOrderingInvalid);
            }
            edges.push(RegionalEdge::Checkpoint {
                producer: dependency_pass_index,
                instance: dependency_instance_index,
            });
        }
    }

    let final_pass_indices = final_pass_indices
        .into_iter()
        .map(|pass_index| pass_index.ok_or(EffectDemandRegionalFallbackReason::FinalPassMissing))
        .collect::<Result<Vec<_>, _>>()?;
    edge_offsets.push(edges.len());
    Ok(RegionalTopology {
        final_pass_indices: std::rc::Rc::from(final_pass_indices),
        outputs,
        edge_offsets,
        edges,
        dependency_edge_count: graph.instances.iter().fold(0usize, |count, instance| {
            count.saturating_add(instance.dependencies.len())
        }),
    })
}

fn region_is_within_domain(region: &EffectRegion, domain: super::EffectRect) -> bool {
    region.rects().iter().all(|rect| {
        rect.x >= domain.x
            && rect.y >= domain.y
            && rect.right() <= domain.right()
            && rect.bottom() <= domain.bottom()
    })
}

fn union_pass_region(
    pass_regions: &mut [EffectRegion],
    pass_index: usize,
    required: &EffectRegion,
    domain: super::EffectRect,
    work_region_bbox_coalesces: &mut usize,
) -> Result<(), EffectDemandRegionalFallbackReason> {
    if required.is_empty() {
        return Ok(());
    }
    if !region_is_within_domain(required, domain) {
        return Err(EffectDemandRegionalFallbackReason::RegionOutsideDomain);
    }
    let (next, coalesced) = pass_regions[pass_index].union_with_diagnostics(required);
    if coalesced {
        *work_region_bbox_coalesces = work_region_bbox_coalesces.saturating_add(1);
    }
    if !region_is_within_domain(&next, domain) {
        return Err(EffectDemandRegionalFallbackReason::RegionOutsideDomain);
    }
    pass_regions[pass_index] = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planner_policy_parser_defaults_and_normalizes_values() {
        for (input, expected) in [
            (None, EffectDemandPlannerPolicy::Legacy),
            (Some("legacy"), EffectDemandPlannerPolicy::Legacy),
            (Some("LEGACY"), EffectDemandPlannerPolicy::Legacy),
            (Some("regional"), EffectDemandPlannerPolicy::Regional),
            (Some(" regional "), EffectDemandPlannerPolicy::Regional),
        ] {
            let parsed = parse_effect_demand_planner_policy(input);
            assert_eq!(parsed.policy, expected);
            assert!(!parsed.unknown_value);
        }
    }

    #[test]
    fn planner_qualified_startup_and_rollback_respect_explicit_overrides() {
        use EffectDemandPlannerPolicy::{Legacy, Regional};
        for (value, profile, native, expected) in [
            (None, None, true, Regional),
            (None, None, false, Legacy),
            (None, Some("qualified"), false, Regional),
            (None, Some("off"), true, Legacy),
            (None, Some("unknown"), true, Legacy),
            (Some("legacy"), Some("qualified"), true, Legacy),
            (Some("regional"), Some("off"), true, Regional),
            (Some("invalid"), Some("qualified"), true, Legacy),
        ] {
            assert_eq!(
                startup_demand_planner_policy(value, profile, native).policy,
                expected
            );
        }
    }

    #[test]
    fn planner_policy_parser_marks_unknown_values_and_defaults_to_legacy() {
        let parsed = parse_effect_demand_planner_policy(Some(" future "));
        assert_eq!(parsed.policy, EffectDemandPlannerPolicy::Legacy);
        assert!(parsed.unknown_value);
    }
}

// Test-only independent traversal retained from P3 as a differential oracle.
#[cfg(test)]
#[path = "render_graph_demand/reference.rs"]
mod reference;
#[cfg(test)]
pub(crate) use reference::p4_reference_solver;
