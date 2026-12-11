use super::*;

#[test]
fn pass_position_map_uses_actual_maximum_id() {
    let passes = [1, 2, 4, 5].into_iter().map(test_pass).collect::<Vec<_>>();

    let position_by_id = build_pass_position_map(&passes);

    assert_eq!(position_by_id.len(), 6);
}

#[test]
fn pass_position_map_preserves_high_gapped_ids() {
    let passes = [1, 3, 8].into_iter().map(test_pass).collect::<Vec<_>>();

    let position_by_id = build_pass_position_map(&passes);

    assert_eq!(position_by_id[1], Some(0));
    assert_eq!(position_by_id[3], Some(1));
    assert_eq!(position_by_id[8], Some(2));
    assert_eq!(position_by_id[2], None);
    assert_eq!(position_by_id[7], None);
}

#[test]
fn fusion_accepts_exact_single_matching_input() {
    let mut builder = fusion_candidate_builder(false, false);

    fuse_compatible_local_stages(&mut builder);

    assert_eq!(builder.passes.len(), 1);
    assert_eq!(builder.passes[0].fused_stages.len(), 1);
}

#[test]
fn fusion_rejects_additional_second_input() {
    let mut builder = fusion_candidate_builder(true, false);

    fuse_compatible_local_stages(&mut builder);

    assert_eq!(builder.passes.len(), 2);
}

#[test]
fn fusion_rejects_wrong_single_input() {
    let mut builder = fusion_candidate_builder(false, true);

    fuse_compatible_local_stages(&mut builder);

    assert_eq!(builder.passes.len(), 2);
}

#[test]
fn interval_sweep_matches_brute_force_reference_fixtures() {
    let fixtures = [
        (
            1,
            vec![lifetime_texture(
                1,
                Some(1),
                Some(1),
                GraphTextureSource::Intermediate,
            )],
        ),
        (
            4,
            vec![
                lifetime_texture(1, Some(1), Some(3), GraphTextureSource::Intermediate),
                lifetime_texture(2, Some(2), Some(4), GraphTextureSource::Intermediate),
            ],
        ),
        (
            6,
            vec![
                lifetime_texture(1, Some(1), Some(2), GraphTextureSource::Intermediate),
                lifetime_texture(2, Some(4), Some(6), GraphTextureSource::Intermediate),
            ],
        ),
        (
            6,
            vec![
                lifetime_texture(1, Some(1), Some(6), GraphTextureSource::Intermediate),
                lifetime_texture(2, Some(2), Some(5), GraphTextureSource::Intermediate),
                lifetime_texture(3, Some(3), Some(4), GraphTextureSource::Intermediate),
            ],
        ),
        (
            3,
            vec![
                lifetime_texture(1, Some(2), Some(2), GraphTextureSource::Intermediate),
                lifetime_texture(2, None, None, GraphTextureSource::Intermediate),
                lifetime_texture(3, Some(1), Some(3), GraphTextureSource::Output),
            ],
        ),
    ];

    for (pass_count, textures) in fixtures {
        let passes = (1..=pass_count)
            .map(|id| test_pass(u16::try_from(id).expect("test pass count fits")))
            .collect::<Vec<_>>();
        assert_eq!(
            peak_live_intermediates(&passes, &textures),
            brute_force_peak(&passes, &textures),
            "fixture with {pass_count} passes"
        );
    }
}

#[test]
fn post_fusion_peak_live_handles_gapped_ids_and_inclusive_lifetimes() {
    let fixtures = [
        (
            vec![1, 2, 4, 5],
            vec![lifetime_texture(
                1,
                Some(4),
                Some(5),
                GraphTextureSource::Intermediate,
            )],
            1,
        ),
        (
            vec![1, 3, 5],
            vec![lifetime_texture(
                1,
                Some(5),
                Some(5),
                GraphTextureSource::Intermediate,
            )],
            1,
        ),
        (
            vec![1, 3, 6, 8],
            vec![
                lifetime_texture(1, Some(3), Some(6), GraphTextureSource::Intermediate),
                lifetime_texture(2, Some(6), Some(6), GraphTextureSource::Intermediate),
            ],
            2,
        ),
    ];

    for (ids, textures, expected_peak) in fixtures {
        let passes = ids.into_iter().map(test_pass).collect::<Vec<_>>();
        assert_eq!(
            brute_force_peak(&passes, &textures),
            expected_peak,
            "semantic reference fixture should define the expected peak"
        );
        assert_eq!(
            peak_live_intermediates(&passes, &textures),
            brute_force_peak(&passes, &textures),
            "stable IDs must resolve through surviving pass order"
        );
    }
}

#[test]
fn compatible_zero_footprint_local_stages_fuse_in_canonical_order() {
    let source = EffectNodeId::new(1).unwrap();
    let matrix = EffectNodeId::new(2).unwrap();
    let tint = EffectNodeId::new(3).unwrap();
    let program = validate_effect_program(EffectProgram {
        id: EffectProgramId::new(10).unwrap(),
        nodes: vec![
            EffectNode::source(source, EffectSource::Backdrop),
            EffectNode::color_matrix(
                matrix,
                source,
                ColorMatrixSpec {
                    matrix: [
                        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
                        1.0,
                    ],
                    bias: [0.0; 4],
                },
            )
            .unwrap(),
            EffectNode::tint(
                tint,
                matrix,
                TintSpec::new([1.0, 0.9, 0.8, 1.0], 0.5).unwrap(),
            ),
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
            program: EffectProgramId::new(10).unwrap(),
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
        panic!("visible local stages must compile to an effect graph");
    };
    let stages = graph
        .passes
        .iter()
        .filter(|pass| pass.kind == RenderPassKind::Fragment)
        .collect::<Vec<_>>();
    assert_eq!(stages.len(), 1);
    assert_eq!(stages[0].fused_stages.len(), 1);
    assert!(matches!(
        stages[0].stage,
        Some(EffectNodeKind::ColorMatrix(_))
    ));
    assert_eq!(
        graph.stats.peak_live_intermediates,
        brute_force_peak(&graph.passes, &graph.textures)
    );
}

#[test]
fn compiled_mid_graph_fusion_preserves_surviving_pass_order_for_peak_live() {
    let (scene, registry) = fused_local_stage_scene(1);
    let region = EffectRegion::from_rect(EffectRect::new(0, 0, 100, 100).unwrap());
    let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
        &scene,
        &region,
        EffectRect::new(0, 0, 100, 100).unwrap(),
        &registry,
    )
    .unwrap() else {
        panic!("fused local stage scene must compile to an effect graph");
    };
    let pass_ids = graph
        .passes
        .iter()
        .map(|pass| pass.id.get())
        .collect::<Vec<_>>();
    assert!(pass_ids.windows(2).any(|pair| pair[1] > pair[0] + 1));
    assert!(
        graph
            .passes
            .iter()
            .any(|pass| !pass.fused_stages.is_empty())
    );
    assert_eq!(
        graph.stats.peak_live_intermediates,
        brute_force_peak(&graph.passes, &graph.textures)
    );
}

#[test]
fn compiled_multiple_fusions_keep_peak_live_exact_for_late_ids() {
    let (scene, registry) = fused_local_stage_scene(3);
    let region = EffectRegion::from_rect(EffectRect::new(0, 0, 200, 100).unwrap());
    let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
        &scene,
        &region,
        EffectRect::new(0, 0, 200, 100).unwrap(),
        &registry,
    )
    .unwrap() else {
        panic!("multiple fused local stage scene must compile to an effect graph");
    };
    let pass_ids = graph
        .passes
        .iter()
        .map(|pass| pass.id.get())
        .collect::<Vec<_>>();
    let gap_count = pass_ids
        .windows(2)
        .filter(|pair| pair[1] > pair[0] + 1)
        .count();
    assert!(gap_count >= 2, "expected multiple fusion-created ID gaps");
    assert!(graph.textures.iter().any(|texture| {
        texture.source == GraphTextureSource::Intermediate
            && texture
                .first_use
                .is_some_and(|first| usize::from(first.get()) > graph.passes.len())
    }));
    assert_eq!(
        graph.stats.peak_live_intermediates,
        brute_force_peak(&graph.passes, &graph.textures)
    );
}

#[test]
fn peak_live_work_scales_with_intervals_and_passes() {
    let passes = (1..=256).map(test_pass).collect::<Vec<_>>();
    let textures = (1..=512)
        .map(|id| lifetime_texture(id, Some(1), Some(256), GraphTextureSource::Intermediate))
        .collect::<Vec<_>>();
    reset_peak_live_work_counters();

    assert_eq!(peak_live_intermediates(&passes, &textures), 512);
    assert_eq!(
        peak_live_work_counters(),
        PeakLiveWorkCounters {
            pass_position_map_entries: 256,
            interval_insertions: 512,
            sweep_steps: 256,
            graph_compiles: 0,
            instance_compiles: 0,
            node_visits: 0,
            program_lookup_map_builds: 0,
            output_map_builds: 0,
        }
    );
}

#[test]
fn c2_effect_workloads_remove_repeated_instance_metadata() {
    let (single_scene, registry) = blur_scene();
    reset_peak_live_work_counters();
    let single_plan = compile_frame_execution_plan(
        &single_scene,
        &EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap()),
        EffectRect::new(0, 0, 1920, 1080).unwrap(),
        &registry,
    )
    .unwrap();
    let single_counters = peak_live_work_counters();

    let base_instance = single_scene.instances[0].clone();
    let single_stats = match &single_plan {
        FrameExecutionPlan::EffectGraph(graph) => graph.stats,
        FrameExecutionPlan::LegacyScene => panic!("single effect must compile to a graph"),
    };
    println!("C2 effect one={single_counters:?} stats={single_stats:?}");
    assert_eq!(single_counters.graph_compiles, 1);
    assert_eq!(single_counters.instance_compiles, 1);
    assert_eq!(single_counters.program_lookup_map_builds, 0);
    assert_eq!(single_counters.output_map_builds, 0);

    for effect_count in [8_usize, 32] {
        let many_instances = (0..effect_count)
            .map(|index| {
                let mut instance = base_instance.clone();
                let id = u64::try_from(index + 1).expect("test effect id fits");
                let region = EffectRegion::from_rect(
                    EffectRect::new(100 + (index as i32) * 40, 80, 160, 120)
                        .expect("test effect region"),
                );
                instance.id = EffectInstanceId::new(id).expect("test effect id is non-zero");
                instance.region = region.clone();
                instance.target_bounds = region.bounding_rect().expect("test effect bounds");
                instance.signature = id;
                instance
            })
            .collect::<Vec<_>>();
        let many_scene = ResolvedEffectScene::new(single_scene.generation, many_instances);
        reset_peak_live_work_counters();
        let many_plan = compile_frame_execution_plan(
            &many_scene,
            &EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap()),
            EffectRect::new(0, 0, 1920, 1080).unwrap(),
            &registry,
        )
        .unwrap();
        let many_counters = peak_live_work_counters();
        let many_stats = match &many_plan {
            FrameExecutionPlan::EffectGraph(graph) => graph.stats,
            FrameExecutionPlan::LegacyScene => panic!("many effects must compile to a graph"),
        };
        println!("C2 effect count={effect_count} counters={many_counters:?} stats={many_stats:?}");
        assert_eq!(many_counters.graph_compiles, 1);
        assert_eq!(many_counters.instance_compiles, effect_count);
        assert_eq!(many_counters.program_lookup_map_builds, 0);
        assert_eq!(many_counters.output_map_builds, 0);
        assert_eq!(
            many_counters.node_visits,
            effect_count * single_counters.node_visits
        );
        assert!(many_counters.node_visits > single_counters.node_visits);
    }
}

#[test]
fn c2_uniform_only_parameter_changes_repeat_graph_work_without_topology_change() {
    let (scene, registry) = blur_scene();
    let mut changed_instance = scene.instances[0].clone();
    changed_instance
        .parameter_block
        .insert(
            EffectParameterId::new(1).expect("test parameter id"),
            EffectUniformValue::Float(0.75),
        )
        .expect("test uniform value");
    changed_instance.signature = changed_instance.signature.wrapping_add(1);
    let changed_scene = ResolvedEffectScene::new(scene.generation, vec![changed_instance]);
    let source_damage = EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap());
    let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();

    reset_peak_live_work_counters();
    let FrameExecutionPlan::EffectGraph(original) =
        compile_frame_execution_plan(&scene, &source_damage, output_bounds, &registry).unwrap()
    else {
        panic!("uniform-only workload must compile to an effect graph");
    };
    let original_counters = peak_live_work_counters();

    reset_peak_live_work_counters();
    let FrameExecutionPlan::EffectGraph(changed) =
        compile_frame_execution_plan(&changed_scene, &source_damage, output_bounds, &registry)
            .unwrap()
    else {
        panic!("uniform-only workload must compile to an effect graph");
    };
    let changed_counters = peak_live_work_counters();

    println!("C2 uniform-only original={original_counters:?} changed={changed_counters:?}");
    assert_eq!(original_counters.program_lookup_map_builds, 0);
    assert_eq!(original_counters.output_map_builds, 0);
    assert_eq!(changed_counters.program_lookup_map_builds, 0);
    assert_eq!(changed_counters.output_map_builds, 0);
    assert_eq!(
        (
            original.stats.passes,
            original.stats.textures,
            original.stats.peak_live_intermediates
        ),
        (
            changed.stats.passes,
            changed.stats.textures,
            changed.stats.peak_live_intermediates
        )
    );
    assert_eq!(original_counters, changed_counters);
}

#[test]
fn c2_geometry_changes_repeat_graph_work_with_new_texture_geometry() {
    let (scene, registry) = blur_scene();
    let mut changed_instance = scene.instances[0].clone();
    changed_instance.region = EffectRegion::from_rect(EffectRect::new(100, 80, 640, 240).unwrap());
    changed_instance.target_bounds = changed_instance.region.bounding_rect().unwrap();
    let changed_scene = ResolvedEffectScene::new(scene.generation, vec![changed_instance]);
    let source_damage = EffectRegion::from_rect(EffectRect::new(0, 0, 1920, 1080).unwrap());
    let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();

    reset_peak_live_work_counters();
    let FrameExecutionPlan::EffectGraph(original) =
        compile_frame_execution_plan(&scene, &source_damage, output_bounds, &registry).unwrap()
    else {
        panic!("original geometry workload must compile to an effect graph");
    };
    let original_counters = peak_live_work_counters();

    reset_peak_live_work_counters();
    let FrameExecutionPlan::EffectGraph(changed) =
        compile_frame_execution_plan(&changed_scene, &source_damage, output_bounds, &registry)
            .unwrap()
    else {
        panic!("changed geometry workload must compile to an effect graph");
    };
    let changed_counters = peak_live_work_counters();

    println!("C2 geometry-animation original={original_counters:?} changed={changed_counters:?}");
    assert_ne!(original.textures, changed.textures);
    assert_eq!(original_counters.graph_compiles, 1);
    assert_eq!(changed_counters.graph_compiles, 1);
    assert_eq!(original_counters.instance_compiles, 1);
    assert_eq!(changed_counters.instance_compiles, 1);
    assert_eq!(original_counters.program_lookup_map_builds, 0);
    assert_eq!(changed_counters.program_lookup_map_builds, 0);
    assert_eq!(original_counters.output_map_builds, 0);
    assert_eq!(changed_counters.output_map_builds, 0);
}

#[test]
fn adaptive_local_fusion_rejects_untransferable_metadata_and_layout() {
    let mutations: &[fn(&mut GraphBuilder)] = &[
        |b| b.passes[1].anchor = EffectAnchor::AfterSurface(99),
        |b| b.passes[1].anchor_scope = EffectAnchorScope::Surface,
        |b| b.passes[1].visual_group = Some(VisualGroupId::new(99).unwrap()),
        |b| b.passes[1].color_conversion = EffectColorConversion::EncodeLinearToSrgb,
        |b| b.passes[1].damage = EffectRegion::empty(),
        |b| b.passes[1].composite_opacity = Some(0.5),
        |b| {
            let input = b.passes[0].inputs[0];
            b.passes[1].inputs.push(input);
        },
        |b| {
            let id = b.passes[1].output.unwrap();
            b.textures[usize::from(id.get() - 1)].width += 1;
        },
        |b| {
            let id = b.passes[1].output.unwrap();
            b.textures[usize::from(id.get() - 1)].working_space =
                EffectWorkingSpace::OutputEncodedSrgb;
        },
    ];
    for (case, mutate) in mutations.iter().enumerate() {
        let mut builder = fusion_candidate_builder(false, false);
        mutate(&mut builder);
        fuse_compatible_local_stages(&mut builder);
        assert_eq!(builder.passes.len(), 2, "unsafe candidate {case}");
    }
}

#[test]
fn adaptive_local_fusion_rejects_fanout_even_with_stale_lifetime_and_pinned_pass() {
    for pin in [false, true] {
        let mut builder = fusion_candidate_builder(false, false);
        let mut extra = builder.passes[1].clone();
        extra.id = GraphPassId::new(3).unwrap();
        extra.kind = RenderPassKind::SceneCapture;
        extra.stage = None;
        extra.inputs.clear();
        if pin {
            extra.checkpoint_dependencies.push(builder.passes[1].id);
        } else {
            extra.inputs.push(builder.passes[0].output.unwrap());
        }
        builder.passes.push(extra);
        fuse_compatible_local_stages(&mut builder);
        assert_eq!(builder.passes.len(), 3);
    }
}

#[test]
fn adaptive_terminal_fusion_keeps_pinned_intermediate_passes() {
    let graph = compile_terminal_fusion_variant(2, EffectRect::new(0, 0, 640, 480).unwrap(), false);
    let mut builder = GraphBuilder {
        passes: graph.passes,
        textures: graph.textures,
    };
    let first_fragment = builder
        .passes
        .iter()
        .find(|pass| pass.kind == RenderPassKind::Fragment)
        .unwrap()
        .id;
    let second_capture = builder
        .passes
        .iter_mut()
        .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
        .nth(1)
        .unwrap();
    second_capture.checkpoint_dependencies.push(first_fragment);
    let stats = fuse_terminal_kawase_composites(&mut builder, true);
    assert_eq!(stats.candidates, 2);
    assert_eq!(stats.fusions, 1);
    assert!(builder.passes.iter().any(|pass| pass.id == first_fragment));
    rebuild_texture_lifetimes(&mut builder);
    assert_eq!(
        peak_live_intermediates(&builder.passes, &builder.textures),
        brute_force_peak(&builder.passes, &builder.textures)
    );
}

#[test]
fn adaptive_fusion_lifetime_rebuild_handles_sparse_texture_ids() {
    let mut builder = fusion_candidate_builder(false, false);
    let old = builder.textures[1].id;
    let new = GraphTextureId::new(u16::MAX).unwrap();
    builder.textures[1].id = new;
    for pass in &mut builder.passes {
        if pass.output == Some(old) {
            pass.output = Some(new);
        }
        for id in &mut pass.inputs {
            if *id == old {
                *id = new;
            }
        }
    }
    rebuild_texture_lifetimes(&mut builder);
    assert_eq!(builder.textures[1].first_use, Some(builder.passes[0].id));
    assert_eq!(builder.textures[1].last_use, Some(builder.passes[1].id));
    fuse_compatible_local_stages(&mut builder);
    assert_eq!(builder.passes.len(), 1);
    rebuild_texture_lifetimes(&mut builder);
    assert_eq!(
        (builder.textures[1].first_use, builder.textures[1].last_use),
        (None, None)
    );
}

fn compare_fusion_optimizer(benchmark: bool) {
    use super::fusion_reference as old;
    use std::{hint::black_box, time::Instant};
    for windows in [1, 3, 15, 32, 128] {
        let bounds = EffectRect::new(0, 0, 16000, 600).unwrap();
        let graph = compile_terminal_fusion_variant(windows, bounds, false);
        let seed = || GraphBuilder {
            passes: graph.passes.clone(),
            textures: graph.textures.clone(),
        };
        let previous = |builder: &mut GraphBuilder| {
            old::fuse_compatible_local_stages(builder);
            let stats = old::fuse_terminal_kawase_composites(builder, true);
            old::rebuild_texture_lifetimes(builder);
            (stats.candidates, stats.fusions, stats.passes_elided)
        };
        let current = |builder: &mut GraphBuilder| {
            fuse_compatible_local_stages(builder);
            let stats = fuse_terminal_kawase_composites(builder, true);
            rebuild_texture_lifetimes(builder);
            (stats.candidates, stats.fusions, stats.passes_elided)
        };
        let mut a = seed();
        let mut b = seed();
        assert_eq!(previous(&mut a), current(&mut b));
        assert_eq!(a.passes, b.passes);
        assert_eq!(a.textures, b.textures);
        if !benchmark {
            continue;
        }
        let run = |baseline: bool| {
            let mut elapsed = std::time::Duration::ZERO;
            for _ in 0..100 {
                let mut builder = seed();
                let start = Instant::now();
                if baseline {
                    black_box(previous(&mut builder));
                } else {
                    black_box(current(&mut builder));
                }
                elapsed += start.elapsed();
                black_box(builder);
            }
            elapsed.as_nanos() as f64 / 100.0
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
            "{windows:3} windows / {:4} passes: old {:.2} us new {:.2} us speedup {:.2}x",
            graph.passes.len(),
            before[2] / 1000.0,
            after[2] / 1000.0,
            before[2] / after[2]
        );
    }
}

#[test]
fn adaptive_fusion_matches_p4_optimizer_on_builtin_graphs() {
    compare_fusion_optimizer(false);
}

#[test]
#[ignore = "manual CPU fusion optimizer benchmark"]
fn benchmark_adaptive_fusion_optimizer() {
    compare_fusion_optimizer(true);
}
