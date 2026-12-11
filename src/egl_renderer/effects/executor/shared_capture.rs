//! Frame-local sharing of identical, fully materialized Replay sources.
//! Logical graph IDs and causal checkpoints stay unchanged.
use super::super::resources::{
    AdmissionChurn, ChainStructure, PhysicalResourcePlan, SharingTopology,
};
use super::*;
use rustc_hash::{FxHashMap, FxHashSet};

const MAX_HELD_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CANDIDATES: usize = 64;

#[derive(Debug, Eq, Hash, PartialEq)]
struct ReplayIdentity {
    target_content: bool,
    group: Option<VisualGroupId>,
    scope: oblivion_one::compositor::EffectAnchorScope,
    domain: (i32, i32, u32, u32),
    indices: Vec<usize>,
}

/// All uniforms and storage layout relevant to the ordinary Kawase shader.
#[derive(Debug, Eq, Hash, PartialEq)]
struct BlurIdentity {
    input: GraphTextureId,
    kind: u8,
    radius: u32,
    variant: u8,
    domain: (i32, i32, u32, u32),
    input_size: (u32, u32),
    output_size: (u32, u32),
}

#[derive(Clone, Copy)]
pub(super) struct SharedPassReuse {
    pub(super) pixels: u64,
    pub(super) blur: bool,
}

/// Closed, contiguous target-content chain. The final result alone escapes.
struct WholeChain {
    owner: GraphTextureId,
    output: GraphTextureId,
    outputs: smallvec::SmallVec<[GraphTextureId; 16]>,
    passes: usize,
    capture_pixels: u64,
    blur_pixels: u64,
}

#[derive(Clone, Copy)]
pub(super) struct WholeChainReuse {
    pub(super) output: GraphTextureId,
    pub(super) passes: usize,
    pub(super) capture_pixels: u64,
    pub(super) blur_pixels: u64,
}

// Bound the number of full lifetime-envelope evaluations under pressure.
// No extra work on the ordinary all-fit path.
const MAX_ADMISSION_TRIALS: usize = 32;
const MAX_ADMISSION_SCAN_ITEMS: usize = 65_536;

#[derive(Clone, Default)]
struct AdmissionGroup {
    owners: Vec<GraphTextureId>,
    bytes: u64,
    work: u64,
    first: usize,
    // P7 ordinary blur and P26 full transient capture candidates.
    blur_passes: Vec<usize>,
    capture_passes: Vec<usize>,
}

fn instance_root(
    parents: &mut FxHashMap<EffectInstanceId, EffectInstanceId>,
    id: EffectInstanceId,
) -> EffectInstanceId {
    let parent = *parents.entry(id).or_insert(id);
    if parent == id {
        return id;
    }
    let root = instance_root(parents, parent);
    parents.insert(id, root);
    root
}

fn join_instances(
    parents: &mut FxHashMap<EffectInstanceId, EffectInstanceId>,
    a: EffectInstanceId,
    b: EffectInstanceId,
) {
    let a = instance_root(parents, a);
    let b = instance_root(parents, b);
    if a != b {
        parents.insert(b, a);
    }
}

/// Switch all groups to a common predicted-nanosecond basis, or none.
/// Mixing a nominal work count with nanoseconds would bias the ordering.
fn calibrate_groups(
    groups: &mut [AdmissionGroup],
    mut predict: impl FnMut(usize) -> Option<u64>,
) -> bool {
    let mut scores = smallvec::SmallVec::<[u64; 8]>::new();
    for group in groups.iter() {
        if group.blur_passes.is_empty() {
            return false;
        }
        let Some(score) = group
            .blur_passes
            .iter()
            .try_fold(0u64, |total, &i| total.checked_add(predict(i)?.max(1)))
        else {
            return false;
        };
        scores.push(score);
    }
    for (group, score) in groups.iter_mut().zip(scores) {
        group.work = score;
    }
    true
}

/// Full-chain ranking is atomic. On missing capture or blur evidence,
/// preserve the P25 ranking (or its original nominal fallback).
fn calibrate_full_groups(
    groups: &mut [AdmissionGroup],
    mut predict: impl FnMut(usize) -> Option<u64>,
) -> bool {
    let mut scores = smallvec::SmallVec::<[u64; 8]>::new();
    for group in groups.iter() {
        let mut passes = group
            .blur_passes
            .iter()
            .chain(&group.capture_passes)
            .peekable();
        if passes.peek().is_none() {
            return false;
        }
        let Some(score) = passes.try_fold(0u64, |n, &i| n.checked_add(predict(i)?)) else {
            return false;
        };
        if score == 0 {
            return false;
        }
        scores.push(score);
    }
    for (group, score) in groups.iter_mut().zip(scores) {
        group.work = score;
    }
    true
}

type AdmissionSelection = (FxHashSet<GraphTextureId>, usize, Option<u64>);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct AdmissionPressure {
    peak: u64,
    owner_bytes: u64,
    exposure: u128,
    groups: usize,
    benefit: u128,
}

/// A higher measured capture span can reflect residency stalls rather than
/// avoidable work. Require Pareto non-regression of the conservative memory
/// proxies plus a material predicted benefit before changing the P25 choice.
fn pressure_safe_choice(base: AdmissionPressure, alternative: AdmissionPressure) -> bool {
    alternative.peak <= base.peak
        && alternative.owner_bytes <= base.owner_bytes
        && alternative.exposure <= base.exposure
        && alternative.groups >= base.groups
        && alternative.benefit > base.benefit
        && alternative.benefit.saturating_mul(5) >= base.benefit.saturating_mul(6)
}

// A forecast cannot change an identical decision or rescue a P27 rejection.
// Release measurements: for two trials in a small graph the prepared
// linear sweep is cheaper than constructing the tree. Pressure comparison
// still requires exact incremental exposure even for small graphs.
fn incremental_envelope_worthwhile(scan_items: usize, trials: usize, guarded: bool) -> bool {
    guarded || scan_items > 128 || trials > 2
}

/// Deliberately conservative heuristic, not a bound on GPU cost. Only a
/// two-group comparison with a strict >2x nominal efficiency gap is
/// decisive enough to skip calibration. Integer cross-products avoid
/// division and preserve ties. Overflow of the doubled product means
/// the dominance test cannot succeed.
fn nominal_admission_decisive(groups: &[AdmissionGroup]) -> bool {
    let [a, b] = groups else {
        return false;
    };
    if a.bytes == 0 || b.bytes == 0 || a.work == 0 || b.work == 0 {
        return false;
    }
    let x = u128::from(a.work) * u128::from(b.bytes);
    let y = u128::from(b.work) * u128::from(a.bytes);
    x.min(y)
        .checked_mul(2)
        .is_some_and(|limit| x.max(y) > limit)
}

fn residency_forecast_needed(lazy: bool, identical: bool, pressure_approved: bool) -> bool {
    !lazy || (!identical && pressure_approved)
}

fn selection_pressure(
    groups: &[AdmissionGroup],
    selection: &AdmissionSelection,
    exposure: u128,
) -> Option<AdmissionPressure> {
    let peak = selection.2?;
    let mut result = AdmissionPressure {
        peak,
        exposure,
        groups: selection.1,
        ..Default::default()
    };
    for group in groups {
        if group.owners.iter().all(|id| selection.0.contains(id)) {
            result.owner_bytes = result.owner_bytes.checked_add(group.bytes)?;
            result.benefit = result.benefit.checked_add(u128::from(group.work))?;
        }
    }
    Some(result)
}

/// Greedy ranking by nominal saved work per retained byte. Every accepted
/// prefix is independently certified against the fallback memory envelope.
/// This is not a measured GPU cost or a globally optimal knapsack solution.
#[cfg(test)]
fn admit_groups(
    groups: Vec<AdmissionGroup>,
    available: u64,
    trial_limit: usize,
    mut estimate: impl FnMut(&FxHashSet<GraphTextureId>) -> Option<u64>,
) -> (FxHashSet<GraphTextureId>, usize, Option<u64>) {
    admit_groups_with(groups, available, trial_limit, |set, _| estimate(set))
}

fn admit_groups_with(
    mut groups: Vec<AdmissionGroup>,
    available: u64,
    trial_limit: usize,
    mut estimate: impl FnMut(&FxHashSet<GraphTextureId>, &[GraphTextureId]) -> Option<u64>,
) -> (FxHashSet<GraphTextureId>, usize, Option<u64>) {
    groups.sort_unstable_by(|a, b| {
        (u128::from(b.work) * u128::from(a.bytes.max(1)))
            .cmp(&(u128::from(a.work) * u128::from(b.bytes.max(1))))
            .then_with(|| a.first.cmp(&b.first))
    });
    let mut accepted = FxHashSet::default();
    let mut accepted_groups = 0;
    let mut peak = None;
    for group in groups
        .into_iter()
        .take(trial_limit.min(MAX_ADMISSION_TRIALS))
    {
        accepted.extend(group.owners.iter().copied());
        if let Some(candidate) =
            estimate(&accepted, &group.owners).filter(|&peak| peak <= available)
        {
            accepted_groups += 1;
            peak = Some(candidate);
        } else {
            for owner in group.owners {
                accepted.remove(&owner);
            }
        }
    }
    (accepted, accepted_groups, peak)
}

#[derive(Default)]
pub(super) struct SharedCapturePlan {
    aliases: FxHashMap<GraphPassId, GraphTextureId>,
    duplicate_outputs: FxHashSet<GraphTextureId>,
    // Position is used for order, not numeric pass ID.
    owners: FxHashMap<GraphTextureId, (usize, GraphPassId, u64)>,
    ending: FxHashMap<GraphPassId, Vec<GraphTextureId>>,
    ready: FxHashSet<GraphTextureId>,
    allow_transient: bool,
    adaptive_budget: bool,
    selective_budget: bool,
    incremental_budget: bool,
    incremental_admission_used: bool,
    adaptive_cost_ranking_used: bool,
    opportunity_admission: bool,
    admission_cost_bypassed: bool,
    capture_cost_ranking_used: bool,
    pressure_guard: bool,
    pressure_guard_checked: bool,
    pressure_guard_rejected: bool,
    residency_guard: bool,
    incremental_residency: bool,
    lazy_residency: bool,
    policy_residency: Option<bool>,
    residency_forecast_bypassed: bool,
    residency_shared_prefix: Option<usize>,
    residency_forecasts: Option<(AdmissionChurn, AdmissionChurn)>,
    residency_guard_rejected: bool,
    admitted_owners: Option<FxHashSet<GraphTextureId>>,
    admission_groups: usize,
    admitted_groups: usize,
    fallback_peak_bytes: Option<u64>,
    blur_aliases: FxHashMap<GraphPassId, GraphTextureId>,
    blur_owners: FxHashSet<GraphTextureId>,
    actual_aliases: FxHashMap<GraphTextureId, GraphTextureId>,
    produced_from: FxHashMap<GraphTextureId, GraphTextureId>,
    scene_generation: u64,
    topology_hit: bool,
    physical_plan: Option<std::sync::Arc<PhysicalResourcePlan>>,
    physical_lookup_hit: Option<bool>,
    whole_chains: FxHashMap<GraphPassId, WholeChain>,
    chain_proof_steps: FxHashMap<GraphPassId, Option<GraphTextureId>>,
    certified_chain_outputs: FxHashSet<GraphTextureId>,
}

impl SharedCapturePlan {
    pub(super) fn prepare(
        renderer: &mut EffectExecutionContext<'_>,
        graph: &CompiledFrameGraph,
        demand: &EffectExecutionDemand,
        selection: &EffectExecutionSelection,
        config: EffectDebugConfig,
    ) -> Self {
        // A session owns one immutable structural lookup, including a
        // cached refusal (oversized graph). Dynamic proofs remain local.
        let mut initial = Self::default();
        if renderer.runtime.unified_physical_plan && renderer.runtime.physical_plan_memo {
            let (plan, hit) = renderer
                .runtime
                .effect_resources
                .physical_resource_plan(graph, true);
            initial.physical_plan = plan;
            initial.physical_lookup_hit = Some(hit);
        }
        if !renderer.runtime.shared_capture_dedup
            || renderer.runtime.capture_in_progress
            || config.capture_mode() != EffectDebugCaptureMode::Replay
            || config.kawase_mode() != EffectDebugKawaseMode::Partial
            || renderer.scene.capture_metadata_generation
                != renderer.scene.scene_command_topology_generation
            || renderer.scene.commands.iter().any(|command| {
                matches!(
                    command.layer,
                    EglDrawLayer::LifecycleOverlay(_) | EglDrawLayer::LifecycleResolvedVisual(_)
                )
            })
        {
            return initial;
        }
        let mut result = Self {
            scene_generation: renderer.scene.scene_command_topology_generation,
            adaptive_budget: renderer.runtime.adaptive_graph_resources,
            selective_budget: renderer.runtime.selective_resource_admission,
            incremental_budget: renderer.runtime.incremental_resource_admission,
            opportunity_admission: renderer.runtime.opportunity_admission_cost,
            pressure_guard: renderer.runtime.pressure_aware_admission,
            residency_guard: renderer.runtime.residency_aware_admission,
            incremental_residency: renderer.runtime.incremental_residency_forecast,
            lazy_residency: renderer.runtime.lazy_residency_forecast,
            policy_residency: (renderer.runtime.policy_residency_forecast
                && renderer.runtime.graph_eviction_forecast)
                .then_some(renderer.runtime.cost_aware_eviction),
            ..initial
        };
        if graph
            .passes
            .iter()
            .filter(|pass| {
                matches!(
                    pass.kind,
                    RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
                ) && pass.checkpoint_dependencies.is_empty()
                    && selection.executed_passes.contains(&pass.id)
            })
            .take(2)
            .count()
            < 2
        {
            return result;
        }
        let physical = if result.physical_lookup_hit.is_some() {
            result.physical_plan.take()
        } else {
            renderer
                .runtime
                .effect_resources
                .physical_resource_plan(
                    graph,
                    renderer.runtime.physical_plan_memo
                        && renderer.runtime.incremental_sharing_plan,
                )
                .0
        };
        let topology = physical.as_ref().map(|p| {
            let (topology, hit) = p.sharing_topology(graph);
            result.topology_hit = hit;
            topology
        });
        let position = |id| {
            topology.map_or_else(
                || graph.passes.iter().position(|p| p.id == id),
                |t| t.position(id),
            )
        };
        let mut sources = FxHashMap::<ReplayIdentity, GraphTextureId>::default();
        let mut owner_bytes = 0u64;
        let mut count = 0;
        let capture_positions = if renderer.runtime.unified_physical_plan {
            topology.map(|t| t.capture_positions())
        } else {
            None
        };
        let candidate_count = capture_positions.map_or(graph.passes.len(), |p| p.len());
        for i in 0..candidate_count {
            let pass = &graph.passes[capture_positions.map_or(i, |p| p[i])];
            if !matches!(
                pass.kind,
                RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
            ) || !pass.checkpoint_dependencies.is_empty()
                || !pass.inputs.is_empty()
                || !selection.executed_passes.contains(&pass.id)
            {
                continue;
            }
            count += 1;
            if count > MAX_CANDIDATES {
                break;
            }
            let Some(output) = pass.output else {
                continue;
            };
            let Ok(texture) = graph_texture(graph, output) else {
                continue;
            };
            let target_content = pass.kind == RenderPassKind::SurfaceCapture;
            if texture.source
                != if target_content {
                    GraphTextureSource::CapturedTarget
                } else {
                    GraphTextureSource::CapturedScene
                }
                || texture.working_space
                    != oblivion_one::effects::EffectWorkingSpace::OutputEncodedSrgb
                || texture.width != texture.domain.width
                || texture.height != texture.domain.height
                || texture.origin != oblivion_one::effects::GraphTextureOrigin::BottomLeft
                || texture.first_use != Some(pass.id)
                || topology.map_or_else(
                    || {
                        graph.passes.iter().any(|p| {
                            p.inputs.contains(&output)
                                && matches!(
                                    p.kind,
                                    RenderPassKind::Composite | RenderPassKind::OutputPostProcess
                                )
                        })
                    },
                    |t| t.terminal_input(output),
                )
            {
                continue;
            }
            let Some(last) = texture.last_use else {
                continue;
            };
            let Some(last_position) = position(last) else {
                continue;
            };
            let damage = prepare_effect_execution_region(
                graph,
                pass,
                capture_execution_damage(
                    graph,
                    demand,
                    pass,
                    SceneBaselineAuthority::ReplayRequired,
                    config,
                ),
            );
            let plan = capture_materialization_plan(
                &damage.region,
                Some(texture.domain),
                renderer.scene.current_size,
            );
            if plan.region.rects() != [texture.domain]
                || plan.output_rects.as_slice() != [effect_rect_to_output_rect(texture.domain)]
            {
                continue;
            }
            let indices = capture::indices_for_capture(
                &renderer.scene.capture_layers,
                &renderer.scene.capture_visual_groups,
                pass.anchor,
                target_content,
                pass.visual_group,
                pass.anchor_scope,
            );
            // Surface and solid commands read immutable frame inputs. Exclude
            // all dynamic/special replay sources in this initial policy.
            if indices.len() > 4096
                || indices.iter().any(|&index| {
                    !renderer.scene.commands.get(index).is_some_and(|command| {
                        matches!(
                            command.layer,
                            EglDrawLayer::Surface(_)
                                | EglDrawLayer::Solid(_)
                                | EglDrawLayer::SolidRgba(_)
                        )
                    })
                })
            {
                continue;
            }
            let key = ReplayIdentity {
                target_content,
                group: pass.visual_group,
                scope: pass.anchor_scope,
                domain: (
                    texture.domain.x,
                    texture.domain.y,
                    texture.width,
                    texture.height,
                ),
                indices,
            };
            if let Some(&owner) = sources.get(&key) {
                if owner == output {
                    continue;
                }
                let Ok(owner_plan) = graph_texture(graph, owner) else {
                    continue;
                };
                let bytes = u64::from(texture.width)
                    .saturating_mul(u64::from(texture.height))
                    .saturating_mul(4);
                if !result.owners.contains_key(&owner) {
                    if owner_bytes.saturating_add(bytes) > MAX_HELD_BYTES {
                        continue;
                    }
                    let Some(owner_last) = owner_plan.last_use else {
                        continue;
                    };
                    let Some(owner_position) = position(owner_last) else {
                        continue;
                    };
                    owner_bytes += bytes;
                    result
                        .owners
                        .insert(owner, (owner_position, owner_last, bytes));
                }
                let end = result.owners.get_mut(&owner).unwrap();
                if last_position > end.0 {
                    end.0 = last_position;
                    end.1 = last;
                }
                result.aliases.insert(pass.id, owner);
                result.duplicate_outputs.insert(output);
            } else {
                sources.insert(key, output);
            }
        }
        if renderer.runtime.shared_blur_dedup && !result.aliases.is_empty() {
            result.prepare_blurs(
                renderer,
                graph,
                demand,
                selection,
                config,
                &mut owner_bytes,
                topology,
            );
        }
        if renderer.runtime.whole_chain_dedup && !result.blur_aliases.is_empty() {
            result.prepare_whole_chains(renderer, graph, selection, topology);
        }
        for (&id, &(_, end, _)) in &result.owners {
            result.ending.entry(end).or_default().push(id);
        }
        result.physical_plan = physical;
        result
    }

    fn prepare_blurs(
        &mut self,
        renderer: &EffectExecutionContext<'_>,
        graph: &CompiledFrameGraph,
        demand: &EffectExecutionDemand,
        selection: &EffectExecutionSelection,
        config: EffectDebugConfig,
        owner_bytes: &mut u64,
        topology: Option<&SharingTopology>,
    ) {
        // The plan predicts equivalence; execution separately proves that
        // each input actually aliases the expected logical producer.
        let mut canonical = FxHashMap::default();
        let mut candidates = FxHashMap::<BlurIdentity, GraphTextureId>::default();
        let retained = super::retained::retained_output_plan_for_graph(renderer.runtime, graph);
        let mut count = 0;
        let pass_position = |id| {
            topology.map_or_else(
                || graph.passes.iter().position(|p| p.id == id),
                |t| t.position(id),
            )
        };
        for pass in &graph.passes {
            if !selection.executed_passes.contains(&pass.id) {
                continue;
            }
            let Some(output) = pass.output else {
                continue;
            };
            if let Some(&owner) = self.aliases.get(&pass.id) {
                canonical.insert(output, owner);
                continue;
            }
            if self.owners.contains_key(&output) {
                canonical.insert(output, output);
            }
            if !matches!(
                pass.kind,
                RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
            ) || pass.inputs.len() != 1
                || !pass.checkpoint_dependencies.is_empty()
                || pass.stage.is_some()
                || !pass.fused_stages.is_empty()
                || pass.terminal_kawase.is_some()
                || pass.color_conversion != EffectColorConversion::None
                || retained
                    .as_ref()
                    .is_some_and(|plan| plan.is_candidate_texture(output))
            {
                continue;
            }
            let Some(&input) = canonical.get(&pass.inputs[0]) else {
                continue;
            };
            count += 1;
            if count > 256 {
                break;
            }
            let (Ok(src), Ok(dst)) = (
                graph_texture(graph, pass.inputs[0]),
                graph_texture(graph, output),
            ) else {
                continue;
            };
            if dst.source != GraphTextureSource::Intermediate
                || dst.working_space != oblivion_one::effects::EffectWorkingSpace::LinearSrgb
                || src.origin != dst.origin
                || src.domain != dst.domain
                || dst.first_use != Some(pass.id)
                || dst.width == 0
                || dst.height == 0
                || src.width == 0
                || src.height == 0
            {
                continue;
            }
            let radius = pass.blur_radius.unwrap_or(1.0);
            if !radius.is_finite() || radius < 0.0 {
                continue;
            }
            let damage = prepare_effect_execution_region(
                graph,
                pass,
                capture_execution_damage(
                    graph,
                    demand,
                    pass,
                    SceneBaselineAuthority::ReplayRequired,
                    config,
                ),
            );
            if damage.region.rects() != [dst.domain] {
                continue;
            }
            let down = pass.kind == RenderPassKind::DualKawaseDownsample;
            let variant = if down {
                topology.map_or_else(
                    || super::pass_exec::ordinary_downsample_variant(graph, pass),
                    |t| {
                        u8::from(
                            t.first_downsample(pass.instance) != Some(pass.id)
                                || src.working_space
                                    == oblivion_one::effects::EffectWorkingSpace::LinearSrgb,
                        )
                    },
                )
            } else {
                upsample_shader_variant(
                    renderer.runtime.canonical_blur_semantics_policy,
                    true,
                    pass.final_kawase_upsample,
                ) as u8
            };
            let key = BlurIdentity {
                input,
                kind: u8::from(!down),
                radius: radius.to_bits(),
                variant,
                domain: (
                    dst.domain.x,
                    dst.domain.y,
                    dst.domain.width,
                    dst.domain.height,
                ),
                input_size: (src.width, src.height),
                output_size: (dst.width, dst.height),
            };
            let Some(last) = dst.last_use else {
                continue;
            };
            let Some(position) = pass_position(last) else {
                continue;
            };
            if let Some(&owner) = candidates.get(&key) {
                if owner == output {
                    continue;
                }
                let bytes = u64::from(dst.width)
                    .saturating_mul(u64::from(dst.height))
                    .saturating_mul(8);
                if !self.owners.contains_key(&owner) {
                    if owner_bytes.saturating_add(bytes) > MAX_HELD_BYTES {
                        continue;
                    }
                    let Ok(owner_plan) = graph_texture(graph, owner) else {
                        continue;
                    };
                    let Some(end) = owner_plan.last_use else {
                        continue;
                    };
                    let Some(end_pos) = pass_position(end) else {
                        continue;
                    };
                    *owner_bytes += bytes;
                    self.owners.insert(owner, (end_pos, end, bytes));
                    self.blur_owners.insert(owner);
                }
                let end = self.owners.get_mut(&owner).unwrap();
                if position > end.0 {
                    end.0 = position;
                    end.1 = last;
                }
                self.blur_aliases.insert(pass.id, owner);
                canonical.insert(output, owner);
            } else {
                candidates.insert(key, output);
                canonical.insert(output, output);
            }
        }
    }

    /// Collapse only a pair of closed, unbranched, contiguous SurfaceCapture
    /// + Kawase chains already proven equivalent by P14. No checkpoint
    /// publication or retained output promotion may be elided.
    fn prepare_whole_chains(
        &mut self,
        renderer: &EffectExecutionContext<'_>,
        graph: &CompiledFrameGraph,
        selection: &EffectExecutionSelection,
        topology: Option<&SharingTopology>,
    ) {
        let retained = super::retained::retained_output_plan_for_graph(renderer.runtime, graph);
        let structure = topology.is_none().then(|| ChainStructure::new(graph));
        let chain = |start: usize| -> Option<smallvec::SmallVec<[usize; 16]>> {
            let chain = if let Some(topology) = topology {
                topology.chain(start)?.clone()
            } else {
                structure.as_ref()?.prove(graph, start)?
            };
            for &i in &chain {
                let p = &graph.passes[i];
                if !selection.executed_passes.contains(&p.id)
                    || retained
                        .as_ref()
                        .is_some_and(|r| p.output.is_some_and(|out| r.is_candidate_texture(out)))
                {
                    return None;
                }
            }
            let next = graph.passes.get(start + chain.len())?;
            if !selection.executed_passes.contains(&next.id) {
                return None;
            }
            Some(chain)
        };
        for (duplicate_start, duplicate_root) in graph.passes.iter().enumerate() {
            let Some(&root_owner) = self.aliases.get(&duplicate_root.id) else {
                continue;
            };
            let Some(owner_start) = topology.map_or_else(
                || {
                    graph
                        .passes
                        .iter()
                        .position(|p| p.output == Some(root_owner))
                },
                |t| t.producer(root_owner),
            ) else {
                continue;
            };
            let (Some(owner), Some(duplicate)) = (chain(owner_start), chain(duplicate_start))
            else {
                continue;
            };
            if owner.len() != duplicate.len()
                || owner.last().copied().unwrap_or(usize::MAX) >= duplicate_start
            {
                continue;
            }
            // Require exactly one alias per owner stage. A branch or a third
            // chain keeps the original P14 per-stage lifetime policy.
            let matched = owner
                .iter()
                .zip(&duplicate)
                .enumerate()
                .all(|(j, (&a, &b))| {
                    let (pa, pb) = (&graph.passes[a], &graph.passes[b]);
                    let Some(oa) = pa.output else {
                        return false;
                    };
                    let map = if j == 0 {
                        &self.aliases
                    } else {
                        &self.blur_aliases
                    };
                    map.get(&pb.id) == Some(&oa)
                        && map.values().filter(|&&id| id == oa).count() == 1
                        && self.owners.contains_key(&oa)
                        && !self.chain_proof_steps.contains_key(&pa.id)
                });
            if !matched {
                continue;
            }
            let mut outputs = smallvec::SmallVec::new();
            let mut capture_pixels = 0;
            let mut blur_pixels = 0u64;
            for (j, (&a, &b)) in owner.iter().zip(&duplicate).enumerate() {
                let (pa, pb) = (&graph.passes[a], &graph.passes[b]);
                let oa = pa.output.unwrap();
                let ob = pb.output.unwrap();
                outputs.push(ob);
                let bytes = self.owners[&oa].2;
                self.chain_proof_steps
                    .insert(pa.id, pa.inputs.first().copied());
                if j == 0 {
                    self.aliases.remove(&pb.id);
                    self.duplicate_outputs.remove(&ob);
                    capture_pixels = bytes / 4;
                } else {
                    self.blur_aliases.remove(&pb.id);
                    blur_pixels = blur_pixels.saturating_add(bytes / 8);
                }
                if j + 1 != owner.len() {
                    self.owners.remove(&oa);
                    self.blur_owners.remove(&oa);
                }
            }
            let final_owner = graph.passes[*owner.last().unwrap()].output.unwrap();
            let final_output = *outputs.last().unwrap();
            self.whole_chains.insert(
                duplicate_root.id,
                WholeChain {
                    owner: final_owner,
                    output: final_output,
                    passes: outputs.len(),
                    outputs,
                    capture_pixels,
                    blur_pixels,
                },
            );
        }
    }

    pub(super) fn try_whole_chain(
        &self,
        renderer: &EffectExecutionContext<'_>,
        pass: &CompiledRenderPass,
        textures: &mut HashMap<GraphTextureId, GraphTextureBinding>,
    ) -> Option<WholeChainReuse> {
        let chain = self.whole_chains.get(&pass.id)?;
        if !self.allow_transient
            || self.scene_generation != renderer.scene.scene_command_topology_generation
            || self.scene_generation != renderer.scene.capture_metadata_generation
            || !self.owner_admitted(chain.owner)
            || !self.ready.contains(&chain.owner)
            || !self.certified_chain_outputs.contains(&chain.owner)
            || chain.outputs.iter().any(|id| textures.contains_key(id))
        {
            return None;
        }
        let binding = textures.get(&chain.owner)?;
        renderer
            .runtime
            .effect_resources
            .physical_texture_id(binding)?;
        let alias = GraphTextureBinding::shared_capture_alias(binding.clone().into_texture());
        textures.insert(chain.output, alias);
        Some(WholeChainReuse {
            output: chain.output,
            passes: chain.passes,
            capture_pixels: chain.capture_pixels,
            blur_pixels: chain.blur_pixels,
        })
    }

    pub(super) fn physical_lookup_hit(&self) -> Option<bool> {
        self.physical_lookup_hit
    }
    pub(super) fn physical_plan(&self) -> Option<&std::sync::Arc<PhysicalResourcePlan>> {
        self.physical_plan.as_ref()
    }

    pub(super) fn topology_hit(&self) -> bool {
        self.topology_hit
    }

    pub(super) fn has_whole_chains(&self) -> bool {
        !self.whole_chains.is_empty()
    }

    pub(super) fn held_bytes(&self) -> u64 {
        self.owners.values().map(|(_, _, bytes)| *bytes).sum()
    }

    fn actual_source(&self, id: GraphTextureId) -> GraphTextureId {
        self.actual_aliases.get(&id).copied().unwrap_or(id)
    }

    pub(super) fn is_active(&self) -> bool {
        !self.aliases.is_empty() || !self.blur_aliases.is_empty() || !self.whole_chains.is_empty()
    }

    pub(super) fn suppress_checkpoint_candidate(&self, id: GraphTextureId) -> bool {
        self.duplicate_outputs.contains(&id)
    }

    /// A component includes all owners and aliases connected through effect
    /// instances. This intentionally merges more than the minimum closure:
    /// rejecting a root must never strand a dependent blur stage.
    fn admission_components(
        &self,
        graph: &CompiledFrameGraph,
        collect_cost_work: bool,
        collect_capture_work: bool,
    ) -> Option<Vec<AdmissionGroup>> {
        let mut producers = FxHashMap::default();
        let mut parents = FxHashMap::default();
        for (i, pass) in graph.passes.iter().enumerate() {
            if let Some(id) = pass.output.filter(|id| self.owners.contains_key(id)) {
                if producers.insert(id, (pass.instance, i)).is_some() {
                    return None;
                }
            }
        }
        if producers.len() != self.owners.len() {
            return None;
        }
        let mut work_by_owner = FxHashMap::<GraphTextureId, u64>::default();
        let mut capture_by_owner = FxHashMap::<GraphTextureId, Vec<usize>>::default();
        let mut blur_by_owner = FxHashMap::<GraphTextureId, Vec<usize>>::default();
        for (position, pass) in graph.passes.iter().enumerate() {
            if let Some(&owner) = self
                .aliases
                .get(&pass.id)
                .or_else(|| self.blur_aliases.get(&pass.id))
            {
                let &(instance, _) = producers.get(&owner)?;
                join_instances(&mut parents, instance, pass.instance);
                let bytes = self.owners.get(&owner)?.2;
                let work = match pass.kind {
                    RenderPassKind::DualKawaseDownsample => (bytes / 8).saturating_mul(5),
                    RenderPassKind::DualKawaseUpsample => (bytes / 8).saturating_mul(8),
                    _ => bytes / 4,
                };
                if collect_cost_work
                    && matches!(
                        pass.kind,
                        RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
                    )
                {
                    blur_by_owner.entry(owner).or_default().push(position);
                }
                if collect_capture_work
                    && matches!(
                        pass.kind,
                        RenderPassKind::SurfaceCapture | RenderPassKind::SceneCapture
                    )
                {
                    capture_by_owner.entry(owner).or_default().push(position);
                }
                let entry = work_by_owner.entry(owner).or_default();
                *entry = entry.saturating_add(work).saturating_add(256);
            }
            if let Some(chain) = self.whole_chains.get(&pass.id) {
                let &(instance, _) = producers.get(&chain.owner)?;
                join_instances(&mut parents, instance, pass.instance);
                // A conservative texel/tap proxy for the entire eliminated
                // chain; no timing data is used for admission authority.
                let work = chain
                    .capture_pixels
                    .saturating_add(chain.blur_pixels.saturating_mul(5))
                    .saturating_add((chain.passes as u64).saturating_mul(256));
                if collect_cost_work {
                    // The P15 structural proof guarantees capture followed
                    // by contiguous ordinary Kawase passes.
                    blur_by_owner
                        .entry(chain.owner)
                        .or_default()
                        .extend(position + 1..position + chain.passes);
                }
                if collect_capture_work {
                    capture_by_owner
                        .entry(chain.owner)
                        .or_default()
                        .push(position);
                }
                let entry = work_by_owner.entry(chain.owner).or_default();
                *entry = entry.saturating_add(work);
            }
        }
        let mut groups = FxHashMap::<EffectInstanceId, AdmissionGroup>::default();
        for (&owner, &(_, _, bytes)) in &self.owners {
            let &(instance, position) = producers.get(&owner)?;
            let root = instance_root(&mut parents, instance);
            let group = groups.entry(root).or_insert_with(|| AdmissionGroup {
                first: position,
                ..Default::default()
            });
            group.owners.push(owner);
            group.first = group.first.min(position);
            group.bytes = group.bytes.saturating_add(bytes);
            group.work = group.work.saturating_add(*work_by_owner.get(&owner)?);
            if let Some(passes) = blur_by_owner.remove(&owner) {
                group.blur_passes.extend(passes);
            }
            if let Some(passes) = capture_by_owner.remove(&owner) {
                group.capture_passes.extend(passes);
            }
        }
        Some(groups.into_values().collect())
    }

    fn owner_admitted(&self, id: GraphTextureId) -> bool {
        self.admitted_owners
            .as_ref()
            .is_none_or(|owners| owners.contains(&id))
    }

    pub(super) fn selective_admission_counts(&self) -> (usize, usize) {
        (self.admission_groups, self.admitted_groups)
    }

    pub(super) fn admitted_owner_bytes(&self) -> u64 {
        self.owners
            .iter()
            .filter(|(id, _)| self.owner_admitted(**id))
            .map(|(_, (_, _, bytes))| *bytes)
            .sum()
    }

    pub(super) fn incremental_admission_used(&self) -> bool {
        self.incremental_admission_used
    }

    pub(super) fn fallback_peak_bytes(&self) -> Option<u64> {
        self.fallback_peak_bytes
    }

    pub(super) fn admission_cost_bypassed(&self) -> bool {
        self.admission_cost_bypassed
    }
    pub(super) fn adaptive_cost_ranking_used(&self) -> bool {
        self.adaptive_cost_ranking_used
    }

    pub(super) fn capture_cost_ranking_used(&self) -> bool {
        self.capture_cost_ranking_used
    }

    pub(super) fn pressure_guard_status(&self) -> (bool, bool) {
        (self.pressure_guard_checked, self.pressure_guard_rejected)
    }

    pub(super) fn residency_forecast_bypassed(&self) -> bool {
        self.residency_forecast_bypassed
    }

    pub(super) fn residency_shared_prefix(&self) -> Option<usize> {
        self.residency_shared_prefix
    }

    pub(super) fn residency_guard_status(
        &self,
    ) -> (Option<(AdmissionChurn, AdmissionChurn)>, bool) {
        (self.residency_forecasts, self.residency_guard_rejected)
    }

    pub(super) fn qualify_transient_budget(
        &mut self,
        cache: &super::super::resources::EffectGlResourceCache,
        graph: &CompiledFrameGraph,
        selection: &EffectExecutionSelection,
        retained: Option<&super::retained::RetainedOutputPlan>,
        physical: Option<&super::super::resources::PhysicalResourcePlan>,
        predictor: Option<&dyn Fn(&CompiledRenderPass, &EffectRegion) -> Option<u64>>,
        capture_predictor: Option<&dyn Fn(&CompiledRenderPass, &EffectRegion) -> Option<u64>>,
        forecast_eligible: bool,
    ) {
        let base_peak = || physical.map_or_else(|| estimate_graph_peak_bytes(graph), |p| p.peak());
        if self.owners.is_empty() {
            return;
        }
        if !self.adaptive_budget {
            let metrics = cache.metrics();
            let extra = self.held_bytes();
            self.allow_transient = base_peak().is_ok_and(|peak| {
                metrics
                    .current_bytes
                    .saturating_add(peak)
                    .saturating_add(extra)
                    <= metrics.budget_bytes
            });
            return;
        }
        // Preserve the cheap existing bound when it is sufficient. Only
        // valid for the ordinary all-pass schedule without promotions or
        // owner retirements that could disappear inside an elided chain.
        let full_selection = selection.executed_passes.len() == graph.passes.len()
            && selection
                .executed_passes
                .iter()
                .zip(&graph.passes)
                .all(|(id, p)| *id == p.id);
        let no_promotions = retained.is_none_or(|plan| plan.candidates.is_empty());
        let no_skipped_owner_retirements = self.whole_chains.is_empty()
            || !graph.passes.iter().enumerate().any(|(i, p)| {
                self.whole_chains.get(&p.id).is_some_and(|chain| {
                    graph.passes[i..i + chain.passes]
                        .iter()
                        .any(|p| self.ending.contains_key(&p.id))
                })
            });
        if full_selection && no_promotions && no_skipped_owner_retirements {
            let (resident, budget) = cache.graph_resident_budget();
            if base_peak().is_ok_and(|peak| {
                resident
                    .checked_add(peak)
                    .and_then(|n| n.checked_add(self.held_bytes()))
                    .is_some_and(|n| n <= budget)
            }) {
                self.allow_transient = true;
                return;
            }
        }
        // Unselected last-use events, retained promotions and extended
        // owners ending inside a potentially elided chain must be charged
        // until cleanup. A P15 chain's *own* intermediates need no extra
        // extension: they are absent on success and normally retire on failure.
        let selected = selection
            .executed_passes
            .iter()
            .copied()
            .collect::<FxHashSet<_>>();
        let mut skipped = FxHashSet::default();
        for (i, p) in graph.passes.iter().enumerate() {
            if let Some(chain) = self.whole_chains.get(&p.id) {
                skipped.extend(graph.passes[i..i + chain.passes].iter().map(|p| p.id));
            }
        }
        let Some(end) = graph.passes.last().map(|p| p.id) else {
            return;
        };
        let promoted = retained
            .into_iter()
            .flat_map(|p| p.candidates.iter().map(|c| c.texture))
            .collect::<FxHashSet<_>>();
        let releases_at_cleanup = |pass| !selected.contains(&pass);
        let release_at =
            |texture: &oblivion_one::effects::GraphTexturePlan, last, admitted: bool| {
                let owner = self.owners.get(&texture.id).filter(|_| admitted);
                let extended = owner.map_or(last, |&(_, end, _)| end);
                if promoted.contains(&texture.id)
                    || releases_at_cleanup(last)
                    || releases_at_cleanup(extended)
                    || (owner.is_some() && skipped.contains(&extended))
                {
                    end
                } else {
                    extended
                }
            };
        let estimate = |owners: Option<&FxHashSet<GraphTextureId>>| {
            let release = |texture: &oblivion_one::effects::GraphTexturePlan, last| {
                release_at(
                    texture,
                    last,
                    owners.is_none_or(|set| set.contains(&texture.id)),
                )
            };
            if let Some(p) = physical {
                p.fallback_peak(graph, release).ok()
            } else {
                super::super::resources::estimate_graph_fallback_peak(graph, release).ok()
            }
        };
        let full_peak = estimate(None);
        let (non_evictable, budget) = cache.graph_admission_budget();
        let available = budget.checked_sub(non_evictable);
        let all_fit = full_peak
            .zip(available)
            .is_some_and(|(peak, available)| peak <= available);
        if !all_fit
            && self.selective_budget
            && let (Some(available), Some(_), Some(mut groups)) = (
                available,
                full_peak,
                self.admission_components(graph, predictor.is_some(), capture_predictor.is_some()),
            )
            && groups.len() > 1
        {
            let count = groups.len();
            // Opt-in gate only withdraws authority from experimental
            // calibrated selection. It never relaxes the nominal budget.
            self.admission_cost_bypassed = self.opportunity_admission
                && predictor.is_some()
                && nominal_admission_decisive(&groups);
            let (predictor, capture_predictor) = if self.admission_cost_bypassed {
                (None, None)
            } else {
                (predictor, capture_predictor)
            };
            let scan_items = graph
                .passes
                .len()
                .saturating_add(graph.textures.len())
                .saturating_add(graph.passes.iter().map(|p| p.inputs.len()).sum::<usize>());
            let trial_limit = (MAX_ADMISSION_SCAN_ITEMS / scan_items.max(1)).max(1);
            let use_tree = self.incremental_budget
                && incremental_envelope_worthwhile(
                    scan_items,
                    count.min(trial_limit).min(MAX_ADMISSION_TRIALS),
                    self.pressure_guard && capture_predictor.is_some(),
                );
            let make_envelope = || {
                physical.filter(|_| use_tree).and_then(|p| {
                    p.incremental_admission(
                        graph,
                        |texture, last| release_at(texture, last, false),
                        |texture, last| {
                            self.owners
                                .contains_key(&texture.id)
                                .then(|| release_at(texture, last, true))
                        },
                    )
                    .ok()
                })
            };
            let full_calibrate = |groups: &mut [AdmissionGroup]| {
                let (Some(blur), Some(capture)) = (predictor, capture_predictor) else {
                    return false;
                };
                calibrate_full_groups(groups, |i| {
                    let pass = graph.passes.get(i)?;
                    let output = graph_texture(graph, pass.output?).ok()?;
                    let region = EffectRegion::from_rect(output.domain);
                    if matches!(
                        pass.kind,
                        RenderPassKind::SurfaceCapture | RenderPassKind::SceneCapture
                    ) {
                        capture(pass, &region)
                    } else {
                        blur(pass, &region)
                    }
                })
            };
            let mut alternative = None;
            // When guarded, do not overwrite the P25 scores. Compare a
            // separate fully certified candidate with the conservative one.
            if self.pressure_guard && capture_predictor.is_some() {
                let mut candidate = groups.clone();
                if full_calibrate(&mut candidate) {
                    alternative = Some(candidate);
                }
            } else {
                self.capture_cost_ranking_used = full_calibrate(&mut groups);
            }
            if self.capture_cost_ranking_used {
                self.adaptive_cost_ranking_used = true;
            } else if let Some(predict) = predictor {
                self.adaptive_cost_ranking_used = calibrate_groups(&mut groups, |i| {
                    let pass = graph.passes.get(i)?;
                    let output = graph_texture(graph, pass.output?).ok()?;
                    predict(pass, &EffectRegion::from_rect(output.domain))
                });
            }
            let mut incremental = make_envelope();
            let used_incremental = incremental.is_some();
            let mut chosen = admit_groups_with(groups, available, trial_limit, |set, group| {
                if let Some(envelope) = incremental.as_mut() {
                    envelope.try_group(group, available)
                } else {
                    estimate(Some(set))
                }
            });
            if let Some(alternative) = alternative {
                self.pressure_guard_checked = true;
                // Without P24, do not double the full-sweep work or accept
                // an alternative whose extra exposure cannot be computed.
                if let Some(base) = incremental.as_ref()
                    && let Some(mut envelope) = make_envelope()
                {
                    let trial = admit_groups_with(
                        alternative.clone(),
                        available,
                        trial_limit,
                        |_, group| envelope.try_group(group, available),
                    );
                    let identical = trial.0 == chosen.0;
                    let pressure_approved = !identical
                        && selection_pressure(&alternative, &chosen, base.exposure())
                            .zip(selection_pressure(
                                &alternative,
                                &trial,
                                envelope.exposure(),
                            ))
                            .is_some_and(|(a, b)| pressure_safe_choice(a, b));
                    let need_forecast = residency_forecast_needed(
                        self.lazy_residency,
                        identical,
                        pressure_approved,
                    );
                    self.residency_forecast_bypassed = self.residency_guard && !need_forecast;
                    if self.residency_guard
                        && need_forecast
                        && forecast_eligible
                        && full_selection
                        && no_promotions
                        && self.aliases.is_empty()
                        && self.blur_aliases.is_empty()
                        && !self.whole_chains.is_empty()
                        && graph.passes.iter().all(|p| {
                            p.checkpoint_dependencies.is_empty()
                                && p.fused_stages.is_empty()
                                && p.terminal_kawase.is_none()
                                && matches!(
                                    p.kind,
                                    RenderPassKind::SurfaceCapture
                                        | RenderPassKind::DualKawaseDownsample
                                        | RenderPassKind::DualKawaseUpsample
                                        | RenderPassKind::Composite
                                )
                        })
                    {
                        let masks = |owners: &FxHashSet<GraphTextureId>| {
                            let mut skip = FxHashSet::default();
                            let mut aliases = FxHashSet::default();
                            for (i, p) in graph.passes.iter().enumerate() {
                                if let Some(chain) = self
                                    .whole_chains
                                    .get(&p.id)
                                    .filter(|c| owners.contains(&c.owner))
                                {
                                    skip.extend(
                                        graph.passes[i..i + chain.passes].iter().map(|p| p.id),
                                    );
                                    aliases.insert(chain.output);
                                }
                            }
                            (skip, aliases)
                        };
                        let base = masks(&chosen.0);
                        let alt = (trial.0 != chosen.0).then(|| masks(&trial.0));
                        let fallback = || {
                            let forecast = |owners: &FxHashSet<GraphTextureId>,
                                            mask: &(
                                FxHashSet<GraphPassId>,
                                FxHashSet<GraphTextureId>,
                            )| {
                                if let Some(cost_aware) = self.policy_residency {
                                    cache.forecast_policy_admission_churn(
                                        graph,
                                        &mask.0,
                                        &mask.1,
                                        cost_aware,
                                        |t, last| release_at(t, last, owners.contains(&t.id)),
                                    )
                                } else {
                                    cache.forecast_admission_churn(
                                        graph,
                                        &mask.0,
                                        &mask.1,
                                        |t, last| release_at(t, last, owners.contains(&t.id)),
                                    )
                                }
                            };
                            let a = forecast(&chosen.0, &base)?;
                            let b = match &alt {
                                Some(mask) => forecast(&trial.0, mask)?,
                                None => a,
                            };
                            Some((a, b))
                        };
                        if self.policy_residency.is_none()
                            && self.incremental_residency
                            && let Some(p) = physical
                            && let Some((a, b, prefix)) = cache
                                .forecast_incremental_admission_churn(
                                    p,
                                    graph,
                                    (&base.0, &base.1),
                                    alt.as_ref().map(|m| (&m.0, &m.1)),
                                    |alternative, t, last| {
                                        let owners = if alternative { &trial.0 } else { &chosen.0 };
                                        release_at(t, last, owners.contains(&t.id))
                                    },
                                )
                        {
                            self.residency_shared_prefix = Some(prefix);
                            self.residency_forecasts = Some((a, b));
                        } else {
                            self.residency_forecasts = fallback();
                        }
                    }
                    if identical {
                        // Identical decision, no new policy authority.
                    } else if pressure_approved {
                        if !self.residency_guard
                            || self
                                .residency_forecasts
                                .is_some_and(|(a, b)| b.no_worse_than(a))
                        {
                            chosen = trial;
                            self.capture_cost_ranking_used = true;
                            self.adaptive_cost_ranking_used = true;
                        } else {
                            self.residency_guard_rejected = true;
                        }
                    } else {
                        self.pressure_guard_rejected = true;
                    }
                } else {
                    self.pressure_guard_rejected = true;
                }
            }
            let (accepted, admitted, peak) = chosen;
            self.incremental_admission_used = used_incremental;
            self.admission_groups = count;
            self.admitted_groups = admitted;
            self.fallback_peak_bytes = peak.or(full_peak);
            self.allow_transient = !accepted.is_empty();
            self.admitted_owners = Some(accepted);
            return;
        }
        self.fallback_peak_bytes = full_peak;
        self.allow_transient = all_fit;
    }

    pub(super) fn mark_ready(
        &mut self,
        renderer: &EffectExecutionContext<'_>,
        graph: &CompiledFrameGraph,
        pass: &CompiledRenderPass,
        textures: &HashMap<GraphTextureId, GraphTextureBinding>,
        detail: Option<ReplayCaptureExecutionDetail>,
        execution_damage: &EffectRegion,
    ) {
        if self.scene_generation != renderer.scene.scene_command_topology_generation
            || self.scene_generation != renderer.scene.capture_metadata_generation
        {
            return;
        }
        if let Some(&expected_input) = self.chain_proof_steps.get(&pass.id) {
            let Some(id) = pass.output else {
                return;
            };
            let Some(binding) = textures.get(&id) else {
                return;
            };
            let Ok(plan) = graph_texture(graph, id) else {
                return;
            };
            let full = execution_damage.rects() == [plan.domain]
                && binding.ownership()
                    == super::super::resources::GraphTextureBindingOwnership::FrameTransient;
            let proven = match expected_input {
                None => detail.is_some_and(|d| {
                    d.execution_pixels == u64::from(plan.width) * u64::from(plan.height)
                        && d.execution_regions == 1
                        && !d.disjoint_overflowed
                }),
                Some(input) => {
                    pass.inputs.as_slice() == [input]
                        && self.certified_chain_outputs.contains(&input)
                }
            };
            if full && proven {
                self.certified_chain_outputs.insert(id);
            }
            if self.owners.contains_key(&id)
                && self.owner_admitted(id)
                && self.allow_transient
                && full
                && proven
            {
                self.ready.insert(id);
            }
            return;
        }
        let Some(id) = pass.output.filter(|id| self.owners.contains_key(id)) else {
            return;
        };
        let Some(binding) = textures.get(&id) else {
            return;
        };
        // Resident checkpoint ownership is already charged to the base
        // budget and does not extend a transient lease. Preserve P13 reuse.
        if !self.owner_admitted(id) && !binding.is_checkpoint_cache() {
            return;
        }
        let Some(&(_, _, bytes)) = self.owners.get(&id) else {
            return;
        };
        if self.blur_owners.contains(&id) {
            if self.allow_transient
                && binding.ownership()
                    == super::super::resources::GraphTextureBindingOwnership::FrameTransient
                && let [input] = pass.inputs.as_slice()
                && graph_texture(graph, id)
                    .is_ok_and(|plan| execution_damage.rects() == [plan.domain])
            {
                self.produced_from.insert(id, self.actual_source(*input));
                self.ready.insert(id);
            }
            return;
        }
        let valid = if binding.is_checkpoint_cache() {
            checkpoint_capture_cache_key(graph, pass).is_some_and(|key| {
                renderer
                    .runtime
                    .effect_resources
                    .checkpoint_capture_populated_in_frame(
                        &key,
                        renderer.runtime.effect_resources.checkpoint_frame_serial(),
                    )
            })
        } else {
            self.allow_transient
                && binding.ownership()
                    == super::super::resources::GraphTextureBindingOwnership::FrameTransient
                && detail.is_some_and(|detail| {
                    detail.execution_pixels == bytes / 4
                        && detail.execution_regions == 1
                        && !detail.disjoint_overflowed
                })
        };
        if valid {
            self.ready.insert(id);
        }
    }

    pub(super) fn try_alias(
        &mut self,
        renderer: &EffectExecutionContext<'_>,
        pass: &CompiledRenderPass,
        textures: &mut HashMap<GraphTextureId, GraphTextureBinding>,
    ) -> Option<SharedPassReuse> {
        if self.scene_generation != renderer.scene.scene_command_topology_generation
            || self.scene_generation != renderer.scene.capture_metadata_generation
        {
            return None;
        }
        let (owner, blur) = if let Some(&owner) = self.blur_aliases.get(&pass.id) {
            let [input] = pass.inputs.as_slice() else {
                return None;
            };
            // A failed capture/blur alias leaves its own logical identity,
            // even if the pool happens to recycle the same physical ID.
            if self.produced_from.get(&owner).copied() != Some(self.actual_source(*input))
                || !textures.contains_key(input)
            {
                return None;
            }
            (owner, true)
        } else {
            (*self.aliases.get(&pass.id)?, false)
        };
        let output = pass.output?;
        if !self.ready.contains(&owner) || textures.contains_key(&output) {
            return None;
        }
        let binding = textures.get(&owner)?;
        if !self.owner_admitted(owner) && !binding.is_checkpoint_cache() {
            return None;
        }
        renderer
            .runtime
            .effect_resources
            .physical_texture_id(binding)?;
        let alias = GraphTextureBinding::shared_capture_alias(binding.clone().into_texture());
        textures.insert(output, alias);
        if !self.blur_aliases.is_empty() {
            self.actual_aliases.insert(output, owner);
        }
        Some(SharedPassReuse {
            pixels: self.owners.get(&owner)?.2 / if blur { 8 } else { 4 },
            blur,
        })
    }

    pub(super) fn holds(&self, id: GraphTextureId) -> bool {
        self.ready.contains(&id)
    }

    pub(super) fn release_ended(
        &mut self,
        pass: GraphPassId,
        cache: &mut super::super::resources::EffectGlResourceCache,
        textures: &mut HashMap<GraphTextureId, GraphTextureBinding>,
    ) -> RendererResult<()> {
        if let Some(ids) = self.ending.get(&pass) {
            for &id in ids {
                if self.ready.remove(&id) {
                    if let Some(texture) = textures
                        .remove(&id)
                        .and_then(GraphTextureBinding::into_transient)
                    {
                        cache.release(texture)?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    fn group(ids: &[u16], bytes: u64, work: u64, first: usize) -> AdmissionGroup {
        AdmissionGroup {
            owners: ids
                .iter()
                .map(|&id| GraphTextureId::new(id).unwrap())
                .collect(),
            bytes,
            work,
            first,
            ..Default::default()
        }
    }
    #[test]
    fn incremental_admission_small_graph_uses_sweep_unless_guard_requires_tree() {
        assert!(!incremental_envelope_worthwhile(128, 2, false));
        assert!(incremental_envelope_worthwhile(129, 2, false));
        assert!(incremental_envelope_worthwhile(128, 3, false));
        assert!(incremental_envelope_worthwhile(64, 2, true));
    }

    #[test]
    fn opportunity_admission_requires_strict_two_group_dominance() {
        let a = group(&[1], 40, 100, 0);
        for (bytes, work, expected) in [
            (40, 201, true),
            (40, 200, false),
            (40, 199, false),
            (80, 400, false),
            (80, 401, true),
            (0, 100, false),
            (40, 0, false),
        ] {
            let b = group(&[2], bytes, work, 1);
            assert_eq!(
                nominal_admission_decisive(&[a.clone(), b.clone()]),
                expected
            );
            assert_eq!(nominal_admission_decisive(&[b, a.clone()]), expected);
        }
        assert!(!nominal_admission_decisive(&[a.clone()]));
        assert!(!nominal_admission_decisive(&[a.clone(), a.clone(), a]));
        let a = group(&[1], u64::MAX, u64::MAX, 0);
        let b = group(&[2], u64::MAX, u64::MAX, 1);
        assert!(!nominal_admission_decisive(&[a, b]));
    }

    #[test]
    fn lazy_residency_forecast_only_runs_for_decision_relevant_alternatives() {
        for identical in [false, true] {
            for approved in [false, true] {
                assert!(residency_forecast_needed(false, identical, approved));
                assert_eq!(
                    residency_forecast_needed(true, identical, approved),
                    !identical && approved
                );
            }
        }
    }

    #[test]
    fn pressure_aware_admission_rejects_higher_memory_pressure_and_weak_benefit() {
        let base = AdmissionPressure {
            peak: 69376,
            owner_bytes: 24576,
            exposure: 100000,
            groups: 1,
            benefit: 1000,
        };
        assert!(!pressure_safe_choice(
            base,
            AdmissionPressure {
                peak: 80640,
                owner_bytes: 35840,
                benefit: 10_000,
                ..base
            }
        ));
        assert!(!pressure_safe_choice(
            base,
            AdmissionPressure {
                exposure: 100001,
                benefit: 10_000,
                ..base
            }
        ));
        assert!(!pressure_safe_choice(
            base,
            AdmissionPressure {
                owner_bytes: 24577,
                benefit: 10_000,
                ..base
            }
        ));
        assert!(!pressure_safe_choice(
            base,
            AdmissionPressure {
                benefit: 1199,
                ..base
            }
        ));
        assert!(!pressure_safe_choice(
            base,
            AdmissionPressure {
                groups: 0,
                benefit: 10_000,
                ..base
            }
        ));
        assert!(pressure_safe_choice(
            base,
            AdmissionPressure {
                peak: 65000,
                exposure: 90000,
                benefit: 1200,
                ..base
            }
        ));
    }

    #[test]
    fn capture_aware_admission_cost_atomic_complete_ranking() {
        let mut a = group(&[1], 40, 100, 0);
        let mut b = group(&[2], 40, 200, 1);
        a.blur_passes = vec![0];
        a.capture_passes = vec![1];
        b.blur_passes = vec![2];
        b.capture_passes = vec![3];
        let mut groups = vec![a, b];
        assert!(!calibrate_full_groups(&mut groups, |i| (i != 3).then_some(1000)));
        assert_eq!(
            groups.iter().map(|g| g.work).collect::<Vec<_>>(),
            [100, 200]
        );
        assert!(calibrate_full_groups(&mut groups, |i| Some(if i == 1 {
            2000
        } else {
            100
        })));
        let (chosen, n, _) = admit_groups(groups, 40, 2, |set| Some(set.len() as u64 * 40));
        assert_eq!(n, 1);
        assert!(chosen.contains(&GraphTextureId::new(1).unwrap()));
    }

    #[test]
    fn adaptive_admission_cost_changes_order_only_with_complete_comparable_evidence() {
        let groups = || {
            let mut a = group(&[1], 40, 100, 0);
            a.blur_passes = vec![0, 1];
            let mut b = group(&[2], 40, 200, 1);
            b.blur_passes = vec![2, 3];
            vec![a, b]
        };
        let id = |n| GraphTextureId::new(n).unwrap();
        let mut cold = groups();
        assert!(!calibrate_groups(&mut cold, |i| (i != 3).then_some(100)));
        assert_eq!(cold.iter().map(|g| g.work).collect::<Vec<_>>(), [100, 200]);
        let mut warm = groups();
        assert!(calibrate_groups(&mut warm, |i| Some(if i < 2 {
            1000
        } else {
            50
        })));
        let (selected, n, _) = admit_groups(warm, 40, 2, |set| Some(set.len() as u64 * 40));
        assert_eq!(n, 1);
        assert_eq!(selected, [id(1)].into_iter().collect());
        let mut capture_only = groups();
        capture_only[1].blur_passes.clear();
        assert!(!calibrate_groups(&mut capture_only, |_| Some(100)));
        assert_eq!(capture_only[0].work, 100);
    }

    #[test]
    fn selective_resource_admission_ranks_whole_groups_and_rolls_back_rejected_trials() {
        let groups = vec![
            group(&[1, 2], 40, 100, 0),
            group(&[3], 60, 300, 1),
            group(&[4], 10, 10, 2),
        ];
        let id = |n| GraphTextureId::new(n).unwrap();
        let (accepted, n, peak) = admit_groups(groups, 70, MAX_ADMISSION_TRIALS, |set| {
            Some(
                set.iter()
                    .map(|id| match id.get() {
                        1 | 2 => 20,
                        3 => 60,
                        _ => 10,
                    })
                    .sum(),
            )
        });
        assert_eq!(accepted, [id(3), id(4)].into_iter().collect());
        assert_eq!(n, 2);
        assert_eq!(peak, Some(70));
    }
    #[test]
    fn selective_resource_admission_tie_break_and_trial_cap_are_deterministic() {
        let groups = (1..=40)
            .rev()
            .map(|i| group(&[i], 1, 1, usize::from(i)))
            .collect();
        let mut calls = 0;
        let (accepted, n, peak) = admit_groups(groups, 1, MAX_ADMISSION_TRIALS, |set| {
            calls += 1;
            Some(set.len() as u64)
        });
        assert_eq!(calls, MAX_ADMISSION_TRIALS);
        assert_eq!(n, 1);
        assert_eq!(peak, Some(1));
        assert_eq!(
            accepted,
            [GraphTextureId::new(1).unwrap()].into_iter().collect()
        );
    }
    #[test]
    fn selective_resource_admission_scan_limit_and_invalid_trial_fail_closed() {
        let groups = vec![
            group(&[1], 1, 3, 0),
            group(&[2], 1, 2, 1),
            group(&[3], 1, 1, 2),
        ];
        let id = |n| GraphTextureId::new(n).unwrap();
        let (accepted, n, peak) = admit_groups(groups, 10, 2, |set| {
            if set.contains(&id(1)) { None } else { Some(5) }
        });
        assert_eq!(accepted, [id(2)].into_iter().collect());
        assert_eq!(n, 1);
        assert_eq!(peak, Some(5));
    }

    #[test]
    fn selective_resource_admission_connected_instances_are_transitive() {
        let mut p = FxHashMap::default();
        let id = |n| EffectInstanceId::new(n).unwrap();
        join_instances(&mut p, id(1), id(2));
        join_instances(&mut p, id(3), id(4));
        join_instances(&mut p, id(2), id(4));
        assert_eq!(instance_root(&mut p, id(1)), instance_root(&mut p, id(3)));
        assert_ne!(instance_root(&mut p, id(1)), instance_root(&mut p, id(5)));
    }
}
