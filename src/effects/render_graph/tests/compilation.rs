use super::*;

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
                graph
                    .passes
                    .iter()
                    .any(|pass| pass.id == *dependency && pass.kind == RenderPassKind::Composite)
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
        compile_frame_execution_plan(&scene, &continuous_dirty, output_bounds, &registry).unwrap()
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
        pass.kind == RenderPassKind::Fragment && matches!(pass.stage, Some(EffectNodeKind::Tint(_)))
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

fn gaussian_scene(sigma: f32, region: EffectRegion) -> (ResolvedEffectScene, EffectRegistry) {
    let source = EffectNodeId::new(1).unwrap();
    let blur = EffectNodeId::new(2).unwrap();
    let program = validate_effect_program(EffectProgram {
        id: EffectProgramId::new(1).unwrap(),
        nodes: vec![
            EffectNode::source(source, EffectSource::Backdrop),
            EffectNode::gaussian(blur, source, GaussianBlurSpec::new(sigma).unwrap()),
        ],
        output: blur,
        working_space: EffectWorkingSpace::LinearSrgb,
        alpha_mode: EffectAlphaMode::Opaque,
        outsets: EffectOutsets::ZERO,
        frame_demand: EffectFrameDemand::OnDamage,
        failure_policy: EffectFailurePolicy::Passthrough,
    })
    .unwrap();
    let mut registry = EffectRegistry::empty();
    registry.insert(program).unwrap();
    let instance = test_instance(EffectProgramId::new(1).unwrap(), 1, region);
    (ResolvedEffectScene::new(1, vec![instance]), registry)
}

fn compile_gaussian(sigma: f32, region: EffectRegion, damage: &EffectRegion) -> CompiledFrameGraph {
    let (scene, registry) = gaussian_scene(sigma, region);
    let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
        &scene,
        damage,
        EffectRect::new(0, 0, 1920, 1080).unwrap(),
        &registry,
    )
    .unwrap() else {
        panic!("a Gaussian blur compiles to an effect graph");
    };
    graph
}

#[test]
fn gaussian_compiles_to_reductions_then_separable_kernels() {
    let region = EffectRegion::from_rect(EffectRect::new(400, 300, 640, 360).unwrap());
    let full = EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap());
    for (sigma, levels) in [(3.0_f32, 0_usize), (8.0, 1), (24.0, 3)] {
        let graph = compile_gaussian(sigma, region.clone(), &full);
        let kinds: Vec<_> = graph.passes.iter().map(|pass| pass.kind).collect();
        let mut expected = vec![RenderPassKind::SceneCapture];
        expected.extend(vec![RenderPassKind::GaussianDownsample; levels]);
        expected.extend([
            RenderPassKind::GaussianHorizontal,
            RenderPassKind::GaussianVertical,
            // The fixture anchors its instance to the output.
            RenderPassKind::OutputPostProcess,
        ]);
        assert_eq!(kinds, expected, "sigma {sigma}");

        let spec = GaussianBlurSpec::new(sigma).unwrap();
        for pass in &graph.passes {
            match pass.kind {
                RenderPassKind::GaussianHorizontal | RenderPassKind::GaussianVertical => {
                    assert_eq!(pass.blur_radius, Some(spec.reduced_sigma()));
                }
                _ => assert_eq!(pass.blur_radius, None),
            }
        }

        // Reductions halve (rounding up); the vertical kernel restores full size.
        let capture_output = graph.passes[0].output;
        let capture = graph
            .textures
            .iter()
            .find(|texture| Some(texture.id) == capture_output)
            .unwrap()
            .clone();
        let size_of = |kind: RenderPassKind, nth: usize| {
            let pass = graph
                .passes
                .iter()
                .filter(|pass| pass.kind == kind)
                .nth(nth)
                .unwrap();
            let texture = graph
                .textures
                .iter()
                .find(|texture| Some(texture.id) == pass.output)
                .unwrap();
            (texture.width, texture.height)
        };
        for level in 1..=levels {
            let divisor = 1u32 << level;
            assert_eq!(
                size_of(RenderPassKind::GaussianDownsample, level - 1),
                (
                    capture.width.div_ceil(divisor),
                    capture.height.div_ceil(divisor)
                )
            );
        }
        let divisor = 1u32 << levels;
        assert_eq!(
            size_of(RenderPassKind::GaussianHorizontal, 0),
            (
                capture.width.div_ceil(divisor),
                capture.height.div_ceil(divisor)
            )
        );
        assert_eq!(
            size_of(RenderPassKind::GaussianVertical, 0),
            (capture.width, capture.height)
        );
        for pass in graph.passes.iter().filter(|pass| {
            matches!(
                pass.kind,
                RenderPassKind::GaussianDownsample
                    | RenderPassKind::GaussianHorizontal
                    | RenderPassKind::GaussianVertical
            )
        }) {
            let output = graph
                .textures
                .iter()
                .find(|texture| Some(texture.id) == pass.output)
                .unwrap();
            assert_eq!(output.working_space, EffectWorkingSpace::LinearSrgb);
        }
    }
}

#[test]
fn gaussian_kernels_read_only_what_the_capture_and_previous_pass_supply() {
    // A small source repair: the capture must reach the kernel footprint, and
    // the horizontal pass must run over every row the vertical kernel reads.
    let region = EffectRegion::from_rect(EffectRect::new(400, 300, 640, 360).unwrap());
    let repair = EffectRegion::from_rect(EffectRect::new(700, 450, 8, 8).unwrap());
    let sigma = 20.0_f32;
    let graph = compile_gaussian(sigma, region, &repair);
    let reach =
        i32::try_from(gaussian_sampling_radius(GaussianBlurSpec::new(sigma).unwrap()).unwrap())
            .unwrap();
    let find = |kind: RenderPassKind| graph.passes.iter().find(|pass| pass.kind == kind).unwrap();
    let vertical = find(RenderPassKind::GaussianVertical);
    let horizontal = find(RenderPassKind::GaussianHorizontal);
    let capture = find(RenderPassKind::SceneCapture);

    let output = vertical.damage.bounding_rect().unwrap();
    assert!(
        output.x <= 700 - 3 * 20 && output.y <= 450 - 3 * 20,
        "{output:?}"
    );
    let inner = horizontal.damage.bounding_rect().unwrap();
    let outer = capture.damage.bounding_rect().unwrap();
    for rect in [inner, outer] {
        assert!(
            rect.x <= output.x && rect.y <= output.y,
            "{rect:?} vs {output:?}"
        );
        assert!(
            rect.x + rect.width as i32 >= output.x + output.width as i32
                && rect.y + rect.height as i32 >= output.y + output.height as i32
        );
    }
    assert!(outer.x <= 700 - reach.min(700 - 400) && outer.y <= 450 - reach.min(450 - 300));
}
