//! Test-only P3 traversal oracle. Re-resolves IDs and deduplicates inputs at
//! runtime rather than consuming the prepared adjacency. The shared structural
//! preflight and region primitives are intentionally unchanged.
use super::*;

pub(crate) fn p4_reference_solver(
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
    let metadata = &topology.metadata;
    let final_pass_indices =
        std::rc::Rc::clone(&topology.regional_topology(graph)?.final_pass_indices);
    let producers = topology.producers(graph);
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
        let final_output = final_pass
            .output
            .and_then(|id| metadata.textures.unique(id))
            .ok_or(EffectDemandRegionalFallbackReason::TextureLookupFailed)?;
        let final_output = &graph.textures[final_output];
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
        let output_index = pass
            .output
            .and_then(|id| metadata.textures.unique(id))
            .ok_or(EffectDemandRegionalFallbackReason::TextureLookupFailed)?;
        let output = &graph.textures[output_index];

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

        if pass.kind == RenderPassKind::SceneCapture {
            for dependency_pass_id in &pass.checkpoint_dependencies {
                causal_dependency_edges_considered =
                    causal_dependency_edges_considered.saturating_add(1);
                let dependency_pass_index = metadata
                    .passes
                    .unique(*dependency_pass_id)
                    .ok_or(EffectDemandRegionalFallbackReason::PassLookupFailed)?;
                if dependency_pass_index >= pass_index {
                    return Err(EffectDemandRegionalFallbackReason::DependencyOrderingInvalid);
                }
                let dependency_pass = &graph.passes[dependency_pass_index];
                let dependency_instance_index = metadata
                    .instances
                    .unique(dependency_pass.instance)
                    .ok_or(EffectDemandRegionalFallbackReason::GraphMetadataIncomplete)?;
                let dependency_instance = &graph.instances[dependency_instance_index];
                let required_result = pass_regions[pass_index]
                    .intersect_bounded_within_result(&dependency_instance.output_influence_region);
                if required_result.overflowed {
                    region_representation_overflows =
                        region_representation_overflows.saturating_add(1);
                    visible_clip_fallback_count = visible_clip_fallback_count.saturating_add(1);
                    visible_clip_fallbacks.push(EffectVisibleClipFallback {
                        instance: dependency_instance.id,
                        pass: Some(dependency_pass.id),
                        input_rect_count: required_result.input_rect_count,
                        clip_rect_count: required_result.clip_rect_count,
                    });
                }
                if required_result.region.is_empty() {
                    causal_dependency_pruned_empty =
                        causal_dependency_pruned_empty.saturating_add(1);
                    continue;
                }
                let final_pass_index = final_pass_indices[dependency_instance_index];
                if final_pass_index != dependency_pass_index {
                    return Err(EffectDemandRegionalFallbackReason::DependencyOrderingInvalid);
                }
                let dependency_output_index = dependency_pass
                    .output
                    .and_then(|id| metadata.textures.unique(id))
                    .ok_or(EffectDemandRegionalFallbackReason::TextureLookupFailed)?;
                union_pass_region(
                    &mut pass_regions,
                    dependency_pass_index,
                    &required_result.region,
                    graph.textures[dependency_output_index].domain,
                    &mut work_region_bbox_coalesces,
                )?;
                causal_dependency_propagations = causal_dependency_propagations.saturating_add(1);
            }
            continue;
        }

        if pass.kind == RenderPassKind::SurfaceCapture {
            continue;
        }

        let mut visited_texture_edges = smallvec::SmallVec::<[usize; 4]>::new();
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
            if visited_texture_edges.contains(&producer_index) {
                continue;
            }
            visited_texture_edges.push(producer_index);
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
    let mut passes = Vec::new();
    for (pass_index, pass) in graph.passes.iter().enumerate() {
        let region = &pass_regions[pass_index];
        if region.is_empty() {
            continue;
        }
        max_pass_region_rect_count = max_pass_region_rect_count.max(region.rects().len());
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

    let mut plan_stats = EffectDemandPlanStats {
        repair_rect_count: repair_region.rects().len(),
        dependency_edge_count: graph.instances.iter().fold(0, |count, instance| {
            count.saturating_add(instance.dependencies.len())
        }),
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
        ..EffectDemandPlanStats::default()
    };

    crate::effects::render_graph::reference_pass_plan_stats(
        graph,
        metadata,
        &passes,
        &mut plan_stats,
    );
    Ok(RegionalEffectDemandPlan {
        presentation_output_regions,
        pass_regions,
        final_pass_indices,
        passes,
        execution_region,
        visible_clip_fallbacks,
        plan_stats,
    })
}
