use super::*;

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

    let demand =
        plan_effect_execution_demand(&graph, &graph.instances[0].output_influence_region, false);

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
        area(capture_demand) < u64::from(capture_texture.width) * u64::from(capture_texture.height)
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
        let FrameExecutionPlan::EffectGraph(graph) =
            compile_frame_execution_plan(&scene, &EffectRegion::empty(), output_bounds, &registry)
                .unwrap()
        else {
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
                RenderPassKind::Composite | RenderPassKind::OutputPostProcess => (0.0, 0.0, true),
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
            capture_region: EffectRegion::from_rect(EffectRect::new(476, 226, 849, 549).unwrap()),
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
