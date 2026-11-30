use super::*;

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
            compile_frame_execution_plan(&scene, &source_damage, output_bounds, &registry).unwrap()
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
