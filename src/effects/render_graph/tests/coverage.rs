use super::*;

#[test]
fn analytic_coverage_is_attached_only_to_final_composite() {
    let (scene, registry) = blur_scene();
    let mut instance = scene.instances[0].clone();
    instance.coverage = Some(EffectCoverage {
        blur_level: 0,
        liquid_glass: 0.0,
        glass_style: Default::default(),
        opacity: 1.0,
        rounded_rect: Some(EffectCoverageRoundedRect {
            x: 100.25,
            y: 80.5,
            width: 72.0,
            height: 34.0,
            radius: 17.0,
        }),
        triangle: Some(EffectCoverageTriangle {
            a: [128.0, 110.0],
            b: [142.0, 110.0],
            c: [135.0, 120.0],
        }),
    });
    let region = instance.region.clone();
    let scene = ResolvedEffectScene::new(2, vec![instance.clone()]);
    let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
        &scene,
        &region,
        EffectRect::new(0, 0, 1920, 1080).unwrap(),
        &registry,
    )
    .unwrap() else {
        panic!("effect scene must compile to a render graph");
    };
    let instance_passes = graph
        .passes
        .iter()
        .filter(|pass| pass.instance == instance.id)
        .collect::<Vec<_>>();
    assert!(
        instance_passes
            .iter()
            .any(|pass| { pass.kind == RenderPassKind::SceneCapture && pass.coverage.is_none() })
    );
    assert!(instance_passes.iter().any(|pass| {
        pass.kind == RenderPassKind::DualKawaseDownsample && pass.coverage.is_none()
    }));
    assert!(instance_passes.iter().any(|pass| {
        pass.kind == RenderPassKind::DualKawaseUpsample && pass.coverage.is_none()
    }));
    assert!(instance_passes.iter().any(|pass| {
        pass.kind == RenderPassKind::Composite
            && pass.coverage.as_ref() == instance.coverage.as_ref()
    }));
    assert!(
        instance_passes
            .iter()
            .all(|pass| { pass.kind == RenderPassKind::Composite || pass.coverage.is_none() })
    );

    let (legacy_scene, legacy_registry) = blur_scene();
    let legacy_region = legacy_scene.instances[0].region.clone();
    let FrameExecutionPlan::EffectGraph(legacy_graph) = compile_frame_execution_plan(
        &legacy_scene,
        &legacy_region,
        EffectRect::new(0, 0, 1920, 1080).unwrap(),
        &legacy_registry,
    )
    .unwrap() else {
        panic!("legacy effect scene must compile to a render graph");
    };
    assert!(
        legacy_graph
            .passes
            .iter()
            .all(|pass| pass.coverage.is_none())
    );
    let legacy_composite = legacy_graph
        .passes
        .iter()
        .find(|pass| pass.kind == RenderPassKind::Composite)
        .unwrap();
    assert_eq!(legacy_composite.alpha_mode, EffectAlphaMode::Opaque);

    let mut post_process = legacy_scene.instances[0].clone();
    post_process.anchor = EffectAnchor::OutputPostProcess;
    post_process.scene_order = EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess);
    post_process.coverage = instance.coverage.clone();
    let post_process_scene = ResolvedEffectScene::new(3, vec![post_process.clone()]);
    let FrameExecutionPlan::EffectGraph(post_process_graph) = compile_frame_execution_plan(
        &post_process_scene,
        &post_process.region,
        EffectRect::new(0, 0, 1920, 1080).unwrap(),
        &legacy_registry,
    )
    .unwrap() else {
        panic!("post-process effect scene must compile to a render graph");
    };
    let output_pass = post_process_graph
        .passes
        .iter()
        .find(|pass| pass.kind == RenderPassKind::OutputPostProcess)
        .unwrap();
    assert_eq!(output_pass.coverage, post_process.coverage);
    assert!(
        post_process_graph.passes.iter().all(|pass| {
            pass.kind == RenderPassKind::OutputPostProcess || pass.coverage.is_none()
        })
    );
}
