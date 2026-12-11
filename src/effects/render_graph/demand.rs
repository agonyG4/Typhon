use super::*;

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
    pub(super) plan_stats: EffectDemandPlanStats,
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
    metadata: &GraphMetadataIndex,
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
    let passes = conservative_pass_demands(graph, metadata, &instances);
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
        metadata,
        &demand.passes,
        &demand.conservative_instances,
        &mut demand.plan_stats,
    );
    demand
}

/// Position index preserves first-match and unique-match semantics separately:
/// malformed graphs must keep their existing diagnostic and fallback behavior.
pub(crate) enum GraphIdIndex<K> {
    Inline(smallvec::SmallVec<[K; 16]>),
    Indexed(rustc_hash::FxHashMap<K, (usize, bool)>),
}

impl<K: Copy + Eq + std::hash::Hash> GraphIdIndex<K> {
    pub(super) fn new(ids: impl ExactSizeIterator<Item = K>) -> Self {
        if ids.len() <= 16 {
            return Self::Inline(ids.collect());
        }
        let mut positions = rustc_hash::FxHashMap::default();
        positions.reserve(ids.len());
        for (position, id) in ids.enumerate() {
            positions
                .entry(id)
                .and_modify(|entry: &mut (usize, bool)| entry.1 = false)
                .or_insert((position, true));
        }
        Self::Indexed(positions)
    }

    pub(crate) fn first(&self, id: K) -> Option<usize> {
        match self {
            Self::Inline(ids) => ids.iter().position(|candidate| *candidate == id),
            Self::Indexed(positions) => positions.get(&id).map(|entry| entry.0),
        }
    }

    pub(crate) fn unique(&self, id: K) -> Option<usize> {
        match self {
            Self::Inline(ids) => {
                let mut matches = ids
                    .iter()
                    .enumerate()
                    .filter(|(_, candidate)| **candidate == id);
                let (position, _) = matches.next()?;
                matches.next().is_none().then_some(position)
            }
            Self::Indexed(positions) => positions
                .get(&id)
                .and_then(|&(position, unique)| unique.then_some(position)),
        }
    }

    pub(crate) fn has_duplicates(&self) -> bool {
        match self {
            Self::Inline(ids) => ids
                .iter()
                .enumerate()
                .any(|(position, id)| ids[..position].contains(id)),
            Self::Indexed(positions) => positions.values().any(|entry| !entry.1),
        }
    }
}

/// Structural position indexes shared by both planners and statistics.
/// Reused only for exactly matching graph topology.
pub(crate) struct GraphMetadataIndex {
    pub(crate) instances: GraphIdIndex<EffectInstanceId>,
    pub(crate) passes: GraphIdIndex<GraphPassId>,
    pub(crate) textures: GraphIdIndex<GraphTextureId>,
}

impl GraphMetadataIndex {
    pub(crate) fn new(graph: &CompiledFrameGraph) -> Self {
        Self {
            instances: GraphIdIndex::new(graph.instances.iter().map(|instance| instance.id)),
            passes: GraphIdIndex::new(graph.passes.iter().map(|pass| pass.id)),
            textures: GraphIdIndex::new(graph.textures.iter().map(|texture| texture.id)),
        }
    }
}

#[cfg(test)]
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
    diagnostics: Option<&mut EffectExecutionDemandDiagnostics>,
) -> EffectExecutionDemand {
    let topology = cached_graph_topology(graph);
    plan_effect_execution_demand_with_topology(
        graph,
        &topology,
        repair_region,
        caller_conservative_full,
        full_kawase,
        policy,
        diagnostics,
    )
}

pub(super) fn plan_effect_execution_demand_with_topology(
    graph: &CompiledFrameGraph,
    topology: &PreparedGraphTopology,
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
            topology,
            repair_region,
            caller_conservative_full,
            full_kawase,
            diagnostics.as_deref_mut(),
        );
        demand.plan_stats.planner_policy = policy;
        return demand;
    }

    match plan_regional_effect_demand(
        graph,
        topology,
        repair_region,
        caller_conservative_full,
        full_kawase,
    ) {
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
            if let Some(diagnostics) = diagnostics.as_deref_mut() {
                diagnostics.planner_policy = policy;
            }
            demand
        }
        Err(reason) => {
            let metadata_issue = topology.preflight(graph);
            let mut demand = plan_effect_execution_demand_legacy(
                graph,
                topology,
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
    topology: &PreparedGraphTopology,
    repair_region: &EffectRegion,
    caller_conservative_full: bool,
    full_kawase: bool,
    mut diagnostics: Option<&mut EffectExecutionDemandDiagnostics>,
) -> EffectExecutionDemand {
    let metadata = &topology.metadata;
    let repair_rect_count = repair_region.rects().len();
    if caller_conservative_full {
        if let Some(diagnostics) = diagnostics.as_deref_mut() {
            diagnostics.cause = EffectDemandConservativeCause::CallerConservativeFull;
        }
        return all_visible_instances_with_output_regions(graph, metadata, repair_rect_count);
    }
    if !repair_region.is_empty() && repair_region.bounding_rect().is_none() {
        if let Some(diagnostics) = diagnostics.as_deref_mut() {
            diagnostics.cause = EffectDemandConservativeCause::RepairRegionUnrepresentable;
        }
        return all_visible_instances_with_output_regions(graph, metadata, repair_rect_count);
    }
    if let Some(issue) = topology.preflight(graph) {
        if let Some(diagnostics) = diagnostics.as_deref_mut() {
            diagnostics.cause = EffectDemandConservativeCause::GraphMetadataIncomplete;
            diagnostics.metadata_issue = Some(issue);
        }
        return all_visible_instances_with_output_regions(graph, metadata, repair_rect_count);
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

    // Full-Kawase diagnostics materialize the snapped capture domain, including
    // lattice padding outside the logical capture region. Include that physical
    // extent when propagating causal demand and restoring the scene.
    let full_capture_regions = full_kawase.then(|| {
        let mut regions: Vec<_> = graph
            .instances
            .iter()
            .map(|instance| instance.capture_region.clone())
            .collect();
        for pass in &graph.passes {
            if pass.kind == RenderPassKind::SceneCapture
                && let Some(index) = metadata.instances.unique(pass.instance)
                && let Some(texture) = pass.output.and_then(|id| metadata.textures.unique(id))
            {
                regions[index] =
                    regions[index].union(&EffectRegion::from_rect(graph.textures[texture].domain));
            }
        }
        regions
    });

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
            let Some(dependency_index) = metadata.instances.unique(*dependency_id) else {
                if let Some(diagnostics) = diagnostics.as_deref_mut() {
                    diagnostics.cause = EffectDemandConservativeCause::DependencyLookupFailed;
                }
                return all_visible_instances_with_output_regions(
                    graph,
                    metadata,
                    repair_rect_count,
                );
            };
            let dependency = &graph.instances[dependency_index];
            let capture = full_capture_regions
                .as_ref()
                .map_or(&consumer.capture_region, |regions| &regions[consumer_index]);
            let required_result =
                capture.intersect_bounded_within_result(&dependency.output_influence_region);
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
                    let (next_execution_region, coalesced) = execution_region
                        .union_with_diagnostics(
                            full_capture_regions
                                .as_ref()
                                .map_or(&instance.capture_region, |regions| &regions[index]),
                        );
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
    plan_effect_pass_execution_demand(graph, topology, &mut demand, full_kawase);
    demand
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct TextureProducer {
    pub(crate) pass_index: Option<usize>,
    pub(crate) valid: bool,
}

#[cfg(test)]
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

fn full_pass_region_indexed(
    graph: &CompiledFrameGraph,
    metadata: &GraphMetadataIndex,
    pass: &CompiledRenderPass,
) -> EffectRegion {
    pass.output
        .and_then(|id| metadata.textures.first(id))
        .map_or_else(EffectRegion::empty, |position| {
            EffectRegion::from_rect(graph.textures[position].domain)
        })
}

fn conservative_pass_region(
    graph: &CompiledFrameGraph,
    metadata: &GraphMetadataIndex,
    pass: &CompiledRenderPass,
    output_region: Option<&EffectRegion>,
) -> EffectRegion {
    if matches!(
        pass.kind,
        RenderPassKind::Composite | RenderPassKind::OutputPostProcess
    ) {
        let Some(output_region) = output_region else {
            return full_pass_region_indexed(graph, metadata, pass);
        };
        let authoritative = metadata
            .instances
            .first(pass.instance)
            .map_or(output_region, |position| {
                &graph.instances[position].output_influence_region
            });
        let constrained = pass.damage.union(output_region);
        return pass
            .output
            .and_then(|output| metadata.textures.unique(output))
            .map_or_else(
                || constrained.intersect_bounded_within(authoritative),
                |output_index| {
                    constrained
                        .intersect_bounded_within(authoritative)
                        .intersect_rect(graph.textures[output_index].domain)
                },
            );
    }
    full_pass_region_indexed(graph, metadata, pass)
}

fn conservative_pass_demands(
    graph: &CompiledFrameGraph,
    metadata: &GraphMetadataIndex,
    instances: &[EffectInstanceExecutionDemand],
) -> Vec<EffectPassExecutionDemand> {
    let selected = GraphIdIndex::new(instances.iter().map(|instance| instance.id));
    graph
        .passes
        .iter()
        .map(|pass| EffectPassExecutionDemand {
            id: pass.id,
            output_region: conservative_pass_region(
                graph,
                metadata,
                pass,
                selected
                    .first(pass.instance)
                    .map(|position| &instances[position].output_region),
            ),
        })
        .collect()
}

pub(crate) fn texture_producers(graph: &CompiledFrameGraph) -> Vec<TextureProducer> {
    // Tiny graphs are faster to scan directly than to allocate a hash
    // table. Larger graphs amortize the index and avoid quadratic work.
    const DIRECT_SCAN_LIMIT: usize = 16;
    let by_output =
        if graph.passes.len() <= DIRECT_SCAN_LIMIT || graph.textures.len() <= DIRECT_SCAN_LIMIT {
            None
        } else {
            let mut index = rustc_hash::FxHashMap::default();
            index.reserve(graph.passes.len().min(graph.textures.len()));
            for (pass_index, pass) in graph.passes.iter().enumerate() {
                let Some(output) = pass.output else {
                    continue;
                };
                let producer = index.entry(output).or_insert(TextureProducer {
                    pass_index: None,
                    valid: true,
                });
                if producer.pass_index.replace(pass_index).is_some() {
                    producer.valid = false;
                }
            }
            Some(index)
        };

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
            if let Some(index) = &by_output {
                return index.get(&texture.id).copied().unwrap_or_default();
            }
            let mut producer = TextureProducer::default();
            for (pass_index, pass) in graph.passes.iter().enumerate() {
                if pass.output == Some(texture.id) {
                    producer.valid = producer.pass_index.replace(pass_index).is_none();
                }
            }
            producer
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

#[cfg(test)]
#[derive(Debug)]
pub(super) struct EffectDependencyCoverage {
    pub(super) consumer_pass: GraphPassId,
    pub(super) producer_pass: GraphPassId,
    pub(super) required_input: EffectRegion,
    pub(super) produced_output: EffectRegion,
}

#[cfg(test)]
pub(super) fn debug_effect_dependency_coverage(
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

pub(crate) fn full_region_is_demanded(region: &EffectRegion, domain: EffectRect) -> bool {
    region.bounding_rect().is_none() || (region.rects().len() == 1 && region.rects()[0] == domain)
}

fn update_pass_plan_stats(
    graph: &CompiledFrameGraph,
    metadata: &GraphMetadataIndex,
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
        let pass = metadata
            .passes
            .first(pass_demand.id)
            .map(|position| &graph.passes[position]);
        let full_domain = pass
            .and_then(|pass| pass.output)
            .and_then(|output| metadata.textures.first(output))
            .map(|position| &graph.textures[position])
            .is_some_and(|texture| {
                full_region_is_demanded(&pass_demand.output_region, texture.domain)
            });
        if full_domain {
            stats.full_domain_pass_count = stats.full_domain_pass_count.saturating_add(1);
        } else {
            stats.partial_pass_count = stats.partial_pass_count.saturating_add(1);
        }
        if pass.is_some_and(|pass| conservative_instances.contains(&pass.instance)) {
            stats.pass_conservative_fallbacks = stats.pass_conservative_fallbacks.saturating_add(1);
        }
    }
}

#[cfg(test)]
pub(crate) fn reference_pass_plan_stats(
    graph: &CompiledFrameGraph,
    metadata: &GraphMetadataIndex,
    passes: &[EffectPassExecutionDemand],
    stats: &mut EffectDemandPlanStats,
) {
    update_pass_plan_stats(graph, metadata, passes, &[], stats);
}

fn plan_effect_pass_execution_demand(
    graph: &CompiledFrameGraph,
    topology: &PreparedGraphTopology,
    demand: &mut EffectExecutionDemand,
    full_kawase: bool,
) {
    let metadata = &topology.metadata;
    if demand.is_conservative_full() {
        demand.passes = conservative_pass_demands(graph, metadata, &demand.instances);
        update_pass_plan_stats(
            graph,
            metadata,
            &demand.passes,
            &demand.conservative_instances,
            &mut demand.plan_stats,
        );
        return;
    }

    let producers = topology.producers(graph);
    let mut pass_regions = vec![EffectRegion::empty(); graph.passes.len()];
    let mut conservative_instances = Vec::new();
    let final_passes = topology.legacy_final_passes(graph);
    for instance_demand in &demand.instances {
        let final_pass = metadata
            .instances
            .first(instance_demand.id)
            .and_then(|instance| final_passes[instance])
            .map(|position| (position, &graph.passes[position]));
        let Some((pass_index, pass)) = final_pass else {
            mark_instance_conservative(demand, &mut conservative_instances, instance_demand.id);
            continue;
        };
        let Some(output) = pass.output.and_then(|id| metadata.textures.unique(id)) else {
            mark_instance_conservative(demand, &mut conservative_instances, instance_demand.id);
            continue;
        };
        let output_plan = &graph.textures[output];
        let Some(instance) = metadata
            .instances
            .first(instance_demand.id)
            .map(|position| &graph.instances[position])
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

    let selected_instances = GraphIdIndex::new(demand.instances.iter().map(|instance| instance.id));
    let selected_passes = graph
        .passes
        .iter()
        .map(|pass| selected_instances.first(pass.instance).is_some())
        .collect::<Vec<_>>();
    if full_kawase {
        for (pass_index, pass) in graph.passes.iter().enumerate() {
            if selected_passes[pass_index]
                && matches!(
                    pass.kind,
                    RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
                )
            {
                pass_regions[pass_index] = full_pass_region_indexed(graph, metadata, pass);
            }
        }
    }
    let mut pass_dependency_propagations = 0usize;
    for pass_index in (0..graph.passes.len()).rev() {
        if !selected_passes[pass_index] || pass_regions[pass_index].is_empty() {
            continue;
        }
        let pass = &graph.passes[pass_index];
        let Some(output_id) = pass.output else {
            mark_instance_conservative(demand, &mut conservative_instances, pass.instance);
            continue;
        };
        let Some(output_index) = metadata.textures.unique(output_id) else {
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
        let mut visited_edges = smallvec::SmallVec::<[usize; 4]>::new();
        for input_id in &pass.inputs {
            let Some(input_index) = metadata.textures.unique(*input_id) else {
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
            if visited_edges.contains(&producer_index) {
                continue;
            }
            visited_edges.push(producer_index);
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
            pass_regions[pass_index] = conservative_pass_region(
                graph,
                metadata,
                pass,
                demand.output_region(pass.instance),
            );
        }
        if full_kawase
            && selected_passes[pass_index]
            && matches!(
                pass.kind,
                RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
            )
        {
            pass_regions[pass_index] = full_pass_region_indexed(graph, metadata, pass);
        }
    }
    demand.conservative_instances = conservative_instances;
    demand.passes = graph
        .passes
        .iter()
        .enumerate()
        .filter(|(position, _)| selected_passes[*position])
        .map(|(pass_index, pass)| EffectPassExecutionDemand {
            id: pass.id,
            output_region: pass_regions[pass_index].clone(),
        })
        .collect();
    demand.plan_stats.pass_dependency_propagations = pass_dependency_propagations;
    update_pass_plan_stats(
        graph,
        metadata,
        &demand.passes,
        &demand.conservative_instances,
        &mut demand.plan_stats,
    );
}

pub(crate) fn graph_execution_metadata_issue_indexed(
    graph: &CompiledFrameGraph,
    metadata: &GraphMetadataIndex,
) -> Option<GraphExecutionMetadataIssue> {
    // The compiler records dependencies from checkpoints that precede the
    // current instance. Demand planning relies on that topological ordering,
    // so malformed metadata takes the conservative fallback below.
    for (index, instance) in graph.instances.iter().enumerate() {
        if metadata.instances.unique(instance.id) != Some(index) {
            return Some(GraphExecutionMetadataIssue {
                kind: GraphExecutionMetadataIssueKind::InstanceIdNotUnique,
                instance_id: Some(instance.id),
                dependency_id: None,
                pass_id: None,
                texture_id: None,
            });
        }
        for dependency_id in &instance.dependencies {
            let Some(dependency_index) = metadata.instances.unique(*dependency_id) else {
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
        if metadata.instances.unique(pass.instance).is_none() {
            return Some(GraphExecutionMetadataIssue {
                kind: GraphExecutionMetadataIssueKind::PassInstanceMissingOrNotUnique,
                instance_id: Some(pass.instance),
                dependency_id: None,
                pass_id: Some(pass.id),
                texture_id: None,
            });
        }
        for texture_id in pass.inputs.iter().chain(pass.output.iter()) {
            if metadata.textures.first(*texture_id).is_none() {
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
pub(crate) fn graph_execution_metadata_issue(
    graph: &CompiledFrameGraph,
) -> Option<GraphExecutionMetadataIssue> {
    graph_execution_metadata_issue_indexed(graph, &GraphMetadataIndex::new(graph))
}

#[cfg(test)]
pub(super) fn graph_execution_metadata_is_complete(graph: &CompiledFrameGraph) -> bool {
    graph_execution_metadata_issue(graph).is_none()
}
