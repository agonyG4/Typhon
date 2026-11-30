use super::*;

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
    let one =
        compile_frame_execution_variants(&one, &full_test_damage(bounds), bounds, &registry, true)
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
                    pass.instance == scene.instances[0].id && pass.kind == RenderPassKind::Composite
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
