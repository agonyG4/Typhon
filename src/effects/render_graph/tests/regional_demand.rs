use super::*;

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
    let propagated_first = capture_demand.intersect(&graph.instances[0].output_influence_region);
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
            demand.plan_stats().full_domain_pass_count < demand.plan_stats().pass_count_selected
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
                let Some(input_texture) = graph.textures.iter().find(|t| t.id == *input_id) else {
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
        let rect = EffectRect::new(100 + i32::try_from(index).unwrap() * 70, 50, 90, 60).unwrap();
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
    assert!(regional.plan_stats().pass_count_selected <= legacy.plan_stats().pass_count_selected);
    assert!(regional.instances.len() < legacy.instances.len());
    assert!(regional.plan_stats().pass_count_selected < legacy.plan_stats().pass_count_selected);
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
fn regional_indexed_validation_preserves_duplicate_id_fallback_precedence() {
    let regions: Vec<_> = (0..6)
        .map(|index| EffectRect::new(100 + index * 60, 80 + index * 40, 320, 180).unwrap())
        .collect();
    let mut graph = causal_blur_graph(&regions);
    assert!(graph.passes.len() > 16 && graph.textures.len() > 16);
    let repair = EffectRegion::from_rect(EffectRect::new(120, 100, 5, 5).unwrap());
    let check = |graph: &CompiledFrameGraph, expected| {
        let (regional, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
            graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        );
        let legacy = plan_effect_execution_demand_with_policy(
            graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Legacy,
        );
        assert!(diagnostics.regional_fallback);
        assert_eq!(diagnostics.regional_fallback_reason, expected);
        assert_eq!(regional.instances, legacy.instances);
        assert_eq!(regional.passes, legacy.passes);
        assert_eq!(regional.execution_region, legacy.execution_region);
    };
    graph.textures.push(graph.textures[0].clone());
    graph.passes.push(graph.passes[0].clone());
    check(&graph, EffectDemandRegionalFallbackReason::PassLookupFailed);
    graph.passes.pop();
    check(
        &graph,
        EffectDemandRegionalFallbackReason::TextureLookupFailed,
    );
}

#[test]
fn regional_checkpoint_stamps_reject_duplicate_edges() {
    let mut graph = causal_blur_graph(&[
        EffectRect::new(100, 80, 320, 180).unwrap(),
        EffectRect::new(120, 100, 320, 180).unwrap(),
    ]);
    let capture = graph
        .passes
        .iter_mut()
        .find(|pass| !pass.checkpoint_dependencies.is_empty())
        .unwrap();
    capture
        .checkpoint_dependencies
        .push(capture.checkpoint_dependencies[0]);
    let repair = EffectRegion::from_rect(EffectRect::new(125, 105, 5, 5).unwrap());
    let (regional, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
        &graph,
        &repair,
        false,
        false,
        EffectDemandPlannerPolicy::Regional,
    );
    let legacy = plan_effect_execution_demand_with_policy(
        &graph,
        &repair,
        false,
        false,
        EffectDemandPlannerPolicy::Legacy,
    );
    assert_eq!(
        diagnostics.regional_fallback_reason,
        EffectDemandRegionalFallbackReason::GraphMetadataIncomplete
    );
    assert_eq!(regional.passes, legacy.passes);
}

#[test]
fn regional_prepared_edges_deduplicate_repeated_texture_inputs() {
    let mut graph = causal_blur_graph(&[
        EffectRect::new(100, 80, 320, 180).unwrap(),
        EffectRect::new(160, 120, 320, 180).unwrap(),
    ]);
    let repair = EffectRegion::from_rect(EffectRect::new(180, 140, 5, 5).unwrap());
    let plan = |graph: &CompiledFrameGraph| {
        plan_effect_execution_demand_with_policy_and_diagnostics(
            graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        )
    };
    let (before, diagnostics) = plan(&graph);
    assert!(!diagnostics.regional_fallback);
    let pass = graph
        .passes
        .iter_mut()
        .find(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
        .unwrap();
    pass.inputs.push(pass.inputs[0]);
    let (after, diagnostics) = plan(&graph);
    assert!(!diagnostics.regional_fallback);
    assert_eq!(before, after);
}

#[test]
fn regional_prepared_edges_read_current_sampling_parameters() {
    let mut graph = causal_blur_graph(&[
        EffectRect::new(100, 80, 320, 180).unwrap(),
        EffectRect::new(160, 120, 320, 180).unwrap(),
    ]);
    let repair = EffectRegion::from_rect(EffectRect::new(180, 140, 5, 5).unwrap());
    let plan = |graph: &CompiledFrameGraph| {
        plan_effect_execution_demand_with_policy_and_diagnostics(
            graph,
            &repair,
            false,
            false,
            EffectDemandPlannerPolicy::Regional,
        )
    };
    let (before, diagnostics) = plan(&graph);
    assert!(!diagnostics.regional_fallback);
    let pass = graph
        .passes
        .iter_mut()
        .find(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
        .unwrap();
    let pass_id = pass.id;
    assert!(before.pass_output_region(pass_id).is_some());
    pass.blur_radius = Some(f32::NAN);
    let (_, diagnostics) = plan(&graph);
    assert_eq!(
        diagnostics.regional_fallback_reason,
        EffectDemandRegionalFallbackReason::RequiredInputRegionUnavailable
    );
    graph
        .passes
        .iter_mut()
        .find(|pass| pass.id == pass_id)
        .unwrap()
        .blur_radius = Some(8.0);
    let (_, diagnostics) = plan(&graph);
    assert!(!diagnostics.regional_fallback);
}

#[test]
fn regional_fused_statistics_match_direct_scan() {
    let regions: Vec<_> = (0..12)
        .map(|i| EffectRect::new(100 + i * 60, 80 + i * 20, 320, 180).unwrap())
        .collect();
    let graph = causal_blur_graph(&regions);
    for repair in [
        EffectRegion::empty(),
        EffectRegion::from_rect(EffectRect::new(180, 140, 5, 5).unwrap()),
        EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap()),
    ] {
        for full_kawase in [false, true] {
            let (demand, diagnostics) = plan_effect_execution_demand_with_policy_and_diagnostics(
                &graph,
                &repair,
                false,
                full_kawase,
                EffectDemandPlannerPolicy::Regional,
            );
            assert!(!diagnostics.regional_fallback);
            let full = demand
                .passes
                .iter()
                .filter(|demand| {
                    let pass = graph
                        .passes
                        .iter()
                        .find(|pass| pass.id == demand.id)
                        .unwrap();
                    let texture = graph
                        .textures
                        .iter()
                        .find(|texture| Some(texture.id) == pass.output)
                        .unwrap();
                    full_region_is_demanded(&demand.output_region, texture.domain)
                })
                .count();
            let stats = demand.plan_stats();
            assert_eq!(stats.pass_count_selected, demand.passes.len());
            assert_eq!(stats.full_domain_pass_count, full);
            assert_eq!(stats.partial_pass_count, demand.passes.len() - full);
        }
    }
}

#[test]
fn regional_prepared_solver_matches_p3_reference() {
    compare_prepared_regional_solver(false);
}

#[test]
#[ignore = "manual CPU regional planner benchmark"]
fn benchmark_regional_prepared_solver() {
    compare_prepared_regional_solver(true);
}

fn compare_prepared_regional_solver(benchmark: bool) {
    use crate::effects::render_graph::topology::PreparedGraphTopology;
    use crate::effects::render_graph_demand::{p4_reference_solver, plan_regional_effect_demand};
    use std::{hint::black_box, time::Instant};
    let mut comparisons = 0;
    for windows in [1, 3, 8, 15, 32] {
        let regions: Vec<_> = (0..windows)
            .map(|i| EffectRect::new(100 + (i % 6) * 60, 80 + (i / 6) * 50, 320, 180).unwrap())
            .collect();
        let graph = causal_blur_graph(&regions);
        let topology = PreparedGraphTopology::new(&graph);
        let mut fragmented = EffectRegion::empty();
        for index in 0..12 {
            fragmented.push(EffectRect::new(110 + index * 29, 90 + index * 13, 5, 7).unwrap());
        }
        let damages = [
            EffectRegion::empty(),
            EffectRegion::from_rect(EffectRect::new(125, 105, 5, 5).unwrap()),
            fragmented,
            EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap()),
        ];
        for repair in &damages {
            for full_kawase in [false, true] {
                let a = p4_reference_solver(&graph, &topology, repair, false, full_kawase).unwrap();
                let b = plan_regional_effect_demand(&graph, &topology, repair, false, full_kawase)
                    .unwrap();
                assert_eq!(a.presentation_output_regions, b.presentation_output_regions);
                assert_eq!(a.pass_regions, b.pass_regions);
                assert_eq!(a.final_pass_indices, b.final_pass_indices);
                assert_eq!(a.passes, b.passes);
                assert_eq!(a.execution_region, b.execution_region);
                assert_eq!(a.visible_clip_fallbacks, b.visible_clip_fallbacks);
                assert_eq!(a.plan_stats, b.plan_stats);
                comparisons += 1;
            }
        }
        if !benchmark {
            continue;
        }
        for (name, repair) in [("local", &damages[1]), ("full", &damages[3])] {
            let loops = 100;
            let run = |old: bool| {
                let start = Instant::now();
                for _ in 0..loops {
                    if old {
                        black_box(
                            p4_reference_solver(black_box(&graph), &topology, repair, false, false)
                                .unwrap(),
                        );
                    } else {
                        black_box(
                            plan_regional_effect_demand(
                                black_box(&graph),
                                &topology,
                                repair,
                                false,
                                false,
                            )
                            .unwrap(),
                        );
                    }
                }
                start.elapsed().as_nanos() as f64 / loops as f64
            };
            let mut before = Vec::new();
            let mut after = Vec::new();
            for round in 0..5 {
                if round % 2 == 0 {
                    before.push(run(true));
                    after.push(run(false));
                } else {
                    after.push(run(false));
                    before.push(run(true));
                }
            }
            before.sort_by(f64::total_cmp);
            after.sort_by(f64::total_cmp);
            println!(
                "{windows:2} windows {name}: before {:.1} us after {:.1} us {:.2}x",
                before[2] / 1000.0,
                after[2] / 1000.0,
                before[2] / after[2]
            );
        }
    }
    println!("P4 reference comparisons: {comparisons}");
}
