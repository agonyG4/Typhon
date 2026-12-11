use super::*;
use crate::effects::render_graph::incremental::refresh_variants;

fn fresh(
    scene: &ResolvedEffectScene,
    damage: &EffectRegion,
    bounds: EffectRect,
    registry: &EffectRegistry,
    options: FrameExecutionCompileOptions,
) -> SharedFrameExecutionVariants {
    SharedFrameExecutionVariants::from(
        compile_frame_execution_variants_with_options_uncached(
            scene, damage, bounds, registry, options,
        )
        .unwrap(),
    )
}

fn check_sequence(
    scene: &ResolvedEffectScene,
    damages: &[EffectRegion],
    bounds: EffectRect,
    registry: &EffectRegistry,
    options: FrameExecutionCompileOptions,
) {
    let mut previous = fresh(scene, &damages[0], bounds, registry, options);
    for damage in &damages[1..] {
        let expected = fresh(scene, damage, bounds, registry, options);
        let actual = refresh_variants(&previous, scene, damage, bounds, registry, options)
            .expect("eligible stable graph must refresh incrementally");
        assert_eq!(actual.to_owned_variants(), expected.to_owned_variants());
        assert!(Arc::ptr_eq(
            &actual.checkpoint_dependency_pruning,
            &previous.checkpoint_dependency_pruning
        ));
        if let (Some(a), Some(b)) = (&actual.precomputed_backdrop, &previous.precomputed_backdrop) {
            assert!(Arc::ptr_eq(a, b));
        }
        previous = actual;
    }
}

#[test]
fn incremental_damage_matches_full_graph_for_every_builtin_policy() {
    let (mut scene, registry) = synthesized_builtin_blur_scene(5);
    let bounds = EffectRect::new(0, 0, 2200, 600).unwrap();
    for (index, instance) in scene.instances.iter_mut().enumerate() {
        let rect = EffectRect::new(30 + index as i32 * 350, 40, 80, 60).unwrap();
        instance.region = EffectRegion::from_rect(rect);
        instance.target_bounds = rect;
    }
    let mut fragmented = EffectRegion::empty();
    for index in 0..40 {
        fragmented.push(EffectRect::new(30 + index * 9, 40 + index % 30, 3, 3).unwrap());
    }
    let damages = [
        full_test_damage(bounds),
        EffectRegion::empty(),
        EffectRegion::from_rect(EffectRect::new(35, 45, 4, 5).unwrap()),
        fragmented,
        full_test_damage(bounds),
        EffectRegion::from_rect(EffectRect::new(800, 300, 3, 4).unwrap()),
    ];
    for precomputed_window_blur in [false, true] {
        for terminal_kawase_fusion in [false, true] {
            for checkpoint_dependency_pruning in [false, true] {
                let options = FrameExecutionCompileOptions {
                    precomputed_window_blur,
                    terminal_kawase_fusion,
                    checkpoint_dependency_pruning,
                    ..Default::default()
                };
                let seed = fresh(&scene, &damages[0], bounds, &registry, options);
                assert_eq!(seed.precomputed.is_some(), precomputed_window_blur);
                if let Some(FrameExecutionPlan::EffectGraph(graph)) = seed.precomputed.as_deref() {
                    assert!(
                        graph
                            .passes
                            .iter()
                            .any(|pass| pass.kind == RenderPassKind::NormalizeInput)
                    );
                }
                check_sequence(&scene, &damages, bounds, &registry, options);
            }
        }
    }
}

#[test]
fn incremental_damage_reuses_causal_pruning_and_stable_capture() {
    let (mut scene, registry) = synthesized_builtin_blur_scene(4);
    scene.instances[0].stable_backdrop_signature = Some(77);
    for (index, instance) in scene.instances.iter_mut().enumerate().skip(1) {
        let rect = EffectRect::new(40 + index as i32 * 8, 45, 80, 60).unwrap();
        instance.region = EffectRegion::from_rect(rect);
        instance.target_bounds = rect;
    }
    let bounds = EffectRect::new(0, 0, 640, 480).unwrap();
    let options = FrameExecutionCompileOptions {
        checkpoint_dependency_pruning: true,
        terminal_kawase_fusion: true,
        ..Default::default()
    };
    let damages = [
        full_test_damage(bounds),
        EffectRegion::from_rect(EffectRect::new(55, 60, 4, 4).unwrap()),
        EffectRegion::empty(),
    ];
    let seed = fresh(&scene, &damages[0], bounds, &registry, options);
    assert!(seed.checkpoint_dependency_pruning.stats.edges_before > 0);
    check_sequence(&scene, &damages, bounds, &registry, options);
}

#[test]
fn incremental_shell_backdrop_static_and_rebuild_damage_are_exact() {
    let (mut scene, registry) = synthesized_builtin_blur_scene(1);
    scene.instances[0].backdrop_reuse =
        crate::compositor::EffectBackdropReuse::PrecomputedShellCandidate;
    let point = crate::compositor::SharedBackdropPoint {
        anchor: scene.instances[0].anchor,
        visual_group: scene.instances[0].visual_group.unwrap(),
        scene_order: scene.instances[0].scene_order,
    };
    let scene = scene.with_shared_backdrop_point(Some(point));
    let bounds = EffectRect::new(0, 0, 640, 480).unwrap();
    let damages = [
        full_test_damage(bounds),
        EffectRegion::empty(),
        EffectRegion::from_rect(EffectRect::new(35, 45, 4, 5).unwrap()),
    ];
    for shell_backdrop_static in [false, true] {
        let options = FrameExecutionCompileOptions {
            shell_backdrop_static,
            ..Default::default()
        };
        let seed = fresh(&scene, &damages[0], bounds, &registry, options);
        assert!(seed.precomputed.is_some());
        check_sequence(&scene, &damages, bounds, &registry, options);
    }
}

fn multi_input_scene(heterogeneous: bool) -> (ResolvedEffectScene, EffectRegistry) {
    let backdrop = EffectNodeId::new(1).unwrap();
    let target = EffectNodeId::new(2).unwrap();
    let custom = EffectNodeId::new(3).unwrap();
    let tint = EffectNodeId::new(4).unwrap();
    let mut nodes = vec![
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
    ];
    if heterogeneous {
        nodes.push(EffectNode::tint(tint, custom, TintSpec::WHITE));
    }
    let program = validate_effect_program(EffectProgram {
        id: EffectProgramId::new(12).unwrap(),
        nodes,
        output: if heterogeneous { tint } else { custom },
        working_space: EffectWorkingSpace::LinearSrgb,
        alpha_mode: EffectAlphaMode::Preserve,
        outsets: EffectOutsets::ZERO,
        frame_demand: EffectFrameDemand::OnDamage,
        failure_policy: EffectFailurePolicy::Passthrough,
    })
    .unwrap();
    let (mut scene, _) = blur_scene();
    scene.instances[0].program = program.program.id;
    scene.instances[0].anchor = EffectAnchor::OutputPostProcess;
    let mut registry = EffectRegistry::empty();
    registry.insert(program).unwrap();
    (scene, registry)
}

#[test]
fn incremental_normalize_radius_is_proven_or_full_lowering_is_required() {
    let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
    let damages = [
        full_test_damage(bounds),
        EffectRegion::from_rect(EffectRect::new(120, 100, 3, 4).unwrap()),
        EffectRegion::empty(),
    ];
    let options = FrameExecutionCompileOptions::default();
    for heterogeneous in [false, true] {
        let (scene, registry) = multi_input_scene(heterogeneous);
        let seed = fresh(&scene, &damages[0], bounds, &registry, options);
        let FrameExecutionPlan::EffectGraph(graph) = seed.exact.as_ref() else {
            panic!()
        };
        assert!(
            graph
                .passes
                .iter()
                .any(|pass| pass.kind == RenderPassKind::NormalizeInput)
        );
        if heterogeneous {
            assert!(
                refresh_variants(&seed, &scene, &damages[1], bounds, &registry, options).is_none()
            );
        } else {
            check_sequence(&scene, &damages, bounds, &registry, options);
        }
    }
}

#[test]
fn incremental_clip_fallback_appears_and_clears_without_stale_stats() {
    let (mut scene, registry) = blur_scene();
    let bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
    let mut clip = EffectRegion::from_rect(EffectRect::new(100, 100, 1, 400).unwrap());
    clip.push(EffectRect::new(500, 100, 1, 400).unwrap());
    scene.instances[0].region = clip;
    scene.instances[0].target_bounds = scene.instances[0].region.bounding_rect().unwrap();
    let mut fragmented = EffectRegion::empty();
    for index in 0..MAX_EFFECT_REGION_RECTS {
        fragmented.push(EffectRect::new(80, 100 + index as i32, 500 + index as u32, 200).unwrap());
    }
    let damages = [
        EffectRegion::empty(),
        fragmented,
        full_test_damage(bounds),
        EffectRegion::empty(),
    ];
    let options = FrameExecutionCompileOptions::default();
    let seed = fresh(&scene, &damages[1], bounds, &registry, options);
    let FrameExecutionPlan::EffectGraph(graph) = seed.exact.as_ref() else {
        panic!()
    };
    assert!(graph.stats.visible_clip_fallbacks > 0);
    check_sequence(&scene, &damages, bounds, &registry, options);
}

#[test]
fn incremental_cache_uses_exact_scene_options_and_registry_identity() {
    let (scene, registry) = synthesized_builtin_blur_scene(3);
    let bounds = EffectRect::new(0, 0, 640, 480).unwrap();
    let first = full_test_damage(bounds);
    let second = EffectRegion::from_rect(EffectRect::new(31, 42, 3, 4).unwrap());
    let options = FrameExecutionCompileOptions::default();
    let mut memo = FrameCompileMemo::default();
    memo.store(
        &scene,
        &first,
        bounds,
        &registry,
        options,
        fresh(&scene, &first, bounds, &registry, options),
    );
    let mut generation_only = scene.clone();
    generation_only.generation += 1;
    generation_only.signature ^= 100;
    assert!(
        memo.refresh(&generation_only, &second, bounds, &registry, options)
            .is_some()
    );
    let mut moved = scene.clone();
    moved.instances[0].target_bounds.x += 1;
    assert!(
        memo.refresh(&moved, &second, bounds, &registry, options)
            .is_none()
    );
    let mut changed = scene.clone();
    changed.instances[0].composite_opacity = Some(0.5);
    assert!(
        memo.refresh(&changed, &second, bounds, &registry, options)
            .is_none()
    );
    assert!(
        memo.refresh(
            &scene,
            &second,
            EffectRect::new(0, 0, 641, 480).unwrap(),
            &registry,
            options
        )
        .is_none()
    );
    assert!(
        memo.refresh(
            &scene,
            &second,
            bounds,
            &registry,
            FrameExecutionCompileOptions {
                terminal_kawase_fusion: true,
                ..options
            }
        )
        .is_none()
    );
    assert!(
        memo.refresh(&scene, &second, bounds, &EffectRegistry::empty(), options)
            .is_none()
    );
}

#[test]
fn incremental_shared_compile_hit_skips_lowering_and_matches_reference() {
    let (scene, registry) = synthesized_builtin_blur_scene(3);
    let bounds = EffectRect::new(0, 0, 640, 480).unwrap();
    let first = full_test_damage(bounds);
    let second = EffectRegion::from_rect(EffectRect::new(31, 42, 3, 4).unwrap());
    let options = FrameExecutionCompileOptions {
        precomputed_window_blur: true,
        ..Default::default()
    };
    FRAME_COMPILE_MEMO.with(|memo| memo.borrow_mut().entries.clear());
    compile_shared_frame_execution_variants_with_options(
        &scene, &first, bounds, &registry, options,
    )
    .unwrap();
    reset_peak_live_work_counters();
    let actual = compile_shared_frame_execution_variants_with_options(
        &scene, &second, bounds, &registry, options,
    )
    .unwrap();
    let counters = peak_live_work_counters();
    if crate::effects::render_graph::incremental::enabled() {
        assert_eq!(counters.graph_compiles, 0);
        assert_eq!(counters.instance_compiles, 0);
        assert_eq!(counters.node_visits, 0);
    }
    assert_eq!(
        actual.to_owned_variants(),
        fresh(&scene, &second, bounds, &registry, options).to_owned_variants()
    );
}

#[test]
#[ignore = "manual CPU incremental compilation benchmark"]
fn benchmark_incremental_graph_compile() {
    use std::{hint::black_box, time::Instant};
    for windows in [1, 3, 8, 15, 32] {
        let (scene, registry) = synthesized_builtin_blur_scene(windows);
        let bounds = EffectRect::new(0, 0, 4200, 600).unwrap();
        let options = FrameExecutionCompileOptions {
            checkpoint_dependency_pruning: true,
            terminal_kawase_fusion: true,
            precomputed_window_blur: true,
            ..Default::default()
        };
        let damage = EffectRegion::from_rect(EffectRect::new(40, 45, 3, 4).unwrap());
        let seed = fresh(
            &scene,
            &full_test_damage(bounds),
            bounds,
            &registry,
            options,
        );
        let expected = fresh(&scene, &damage, bounds, &registry, options);
        assert_eq!(
            refresh_variants(&seed, &scene, &damage, bounds, &registry, options)
                .unwrap()
                .to_owned_variants(),
            expected.to_owned_variants()
        );
        let loops = 200;
        let run = |full: bool| {
            let start = Instant::now();
            for _ in 0..loops {
                if full {
                    black_box(fresh(
                        black_box(&scene),
                        &damage,
                        bounds,
                        &registry,
                        options,
                    ));
                } else {
                    black_box(
                        refresh_variants(
                            &seed,
                            black_box(&scene),
                            &damage,
                            bounds,
                            &registry,
                            options,
                        )
                        .unwrap(),
                    );
                }
            }
            start.elapsed().as_nanos() as f64 / loops as f64
        };
        let mut full = Vec::new();
        let mut incremental = Vec::new();
        for round in 0..5 {
            if round % 2 == 0 {
                full.push(run(true));
                incremental.push(run(false));
            } else {
                incremental.push(run(false));
                full.push(run(true));
            }
        }
        full.sort_by(f64::total_cmp);
        incremental.sort_by(f64::total_cmp);
        println!(
            "{windows:2} windows: full {:.1} us, incremental {:.1} us, {:.2}x",
            full[2] / 1000.0,
            incremental[2] / 1000.0,
            full[2] / incremental[2]
        );
    }
}
