use super::*;

#[test]
fn terminal_local_stage_metadata_accepts_color_matrix_tint_noise_order() {
    let color_matrix = EffectNodeKind::ColorMatrix(ColorMatrixSpec::IDENTITY);
    let tint = EffectNodeKind::Tint(crate::effects::TintSpec::WHITE);
    let noise =
        EffectNodeKind::Noise(NoiseSpec::new(NoiseKind::Hash, 0.3).expect("finite Noise stage"));

    assert!(valid_terminal_local_stage_chain(
        &color_matrix,
        &[tint, noise]
    ));
}

#[test]
fn fifteen_builtin_blurs_elide_only_the_terminal_upsample_and_fragment() {
    let bounds = EffectRect::new(0, 0, 2_400, 600).unwrap();
    let off = compile_terminal_fusion_variant(15, bounds, false);
    let on = compile_terminal_fusion_variant(15, bounds, true);

    assert_eq!(off.stats.passes, 135);
    assert_eq!(
        off.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
            .count(),
        15
    );
    assert_eq!(
        off.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::DualKawaseDownsample)
            .count(),
        45
    );
    assert_eq!(
        off.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
            .count(),
        45
    );
    assert_eq!(
        off.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::Fragment)
            .count(),
        15
    );
    assert_eq!(
        off.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::Composite)
            .count(),
        15
    );
    assert_eq!(off.stats.terminal_blur_fusion_candidates, 15);
    assert_eq!(off.stats.terminal_blur_fusions, 0);
    assert_eq!(off.stats.terminal_blur_passes_elided, 0);

    assert_eq!(on.stats.passes, 105);
    assert_eq!(
        on.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::SceneCapture)
            .count(),
        15
    );
    assert_eq!(
        on.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::DualKawaseDownsample)
            .count(),
        45
    );
    assert_eq!(
        on.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
            .count(),
        30
    );
    assert_eq!(
        on.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::Fragment)
            .count(),
        0
    );
    assert_eq!(
        on.passes
            .iter()
            .filter(|pass| pass.kind == RenderPassKind::Composite)
            .count(),
        15
    );
    assert_eq!(on.stats.terminal_blur_fusion_candidates, 15);
    assert_eq!(on.stats.terminal_blur_fusions, 15);
    assert_eq!(on.stats.terminal_blur_passes_elided, 30);
    let live_intermediate_lifetimes = |graph: &CompiledFrameGraph| {
        graph
            .textures
            .iter()
            .filter(|texture| {
                texture.source == GraphTextureSource::Intermediate
                    && texture.first_use.is_some()
                    && texture.last_use.is_some()
            })
            .count()
    };
    assert_eq!(live_intermediate_lifetimes(&off), 105);
    assert_eq!(live_intermediate_lifetimes(&on), 75);
    assert!(on.stats.peak_live_intermediates <= off.stats.peak_live_intermediates);
}

#[test]
fn one_canonical_tail_keeps_composite_id_and_rewrites_its_input() {
    let bounds = EffectRect::new(0, 0, 300, 200).unwrap();
    let off = compile_terminal_fusion_variant(1, bounds, false);
    let on = compile_terminal_fusion_variant(1, bounds, true);
    let instance = EffectInstanceId::new(1).unwrap();
    let kinds = |graph: &CompiledFrameGraph| {
        graph
            .passes
            .iter()
            .filter(|pass| pass.instance == instance)
            .map(|pass| pass.kind)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds(&off),
        [
            RenderPassKind::SceneCapture,
            RenderPassKind::DualKawaseDownsample,
            RenderPassKind::DualKawaseDownsample,
            RenderPassKind::DualKawaseDownsample,
            RenderPassKind::DualKawaseUpsample,
            RenderPassKind::DualKawaseUpsample,
            RenderPassKind::DualKawaseUpsample,
            RenderPassKind::Fragment,
            RenderPassKind::Composite,
        ]
    );
    assert_eq!(
        kinds(&on),
        [
            RenderPassKind::SceneCapture,
            RenderPassKind::DualKawaseDownsample,
            RenderPassKind::DualKawaseDownsample,
            RenderPassKind::DualKawaseDownsample,
            RenderPassKind::DualKawaseUpsample,
            RenderPassKind::DualKawaseUpsample,
            RenderPassKind::Composite,
        ]
    );
    let off_composite = off
        .passes
        .iter()
        .find(|pass| pass.kind == RenderPassKind::Composite)
        .unwrap();
    let on_composite = on
        .passes
        .iter()
        .find(|pass| pass.kind == RenderPassKind::Composite)
        .unwrap();
    assert_eq!(off_composite.id, on_composite.id);
    assert!(off_composite.terminal_kawase.is_none());
    assert!(on_composite.terminal_kawase.is_some());
    assert_eq!(on_composite.inputs.len(), 1);
    let retained_input = on_composite.inputs[0];
    let retained = on
        .textures
        .iter()
        .find(|texture| texture.id == retained_input)
        .unwrap();
    assert_eq!(retained.last_use, Some(on_composite.id));
    let removed_upsample_output = off
        .passes
        .iter()
        .rev()
        .find(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
        .and_then(|pass| pass.output)
        .unwrap();
    let removed_fragment_output = off
        .passes
        .iter()
        .find(|pass| pass.kind == RenderPassKind::Fragment)
        .and_then(|pass| pass.output)
        .unwrap();
    for removed in [removed_upsample_output, removed_fragment_output] {
        let dead = on
            .textures
            .iter()
            .find(|texture| texture.id == removed)
            .unwrap();
        assert_eq!((dead.first_use, dead.last_use), (None, None));
        assert!(
            on.passes
                .iter()
                .all(|pass| !pass.inputs.contains(&removed) && pass.output != Some(removed))
        );
    }
}

#[test]
fn terminal_tail_optimizer_fails_closed_for_unsupported_or_mismatched_metadata() {
    fn candidate_builder() -> GraphBuilder {
        let graph =
            compile_terminal_fusion_variant(1, EffectRect::new(0, 0, 300, 200).unwrap(), false);
        GraphBuilder {
            passes: graph.passes,
            textures: graph.textures,
        }
    }

    fn indices(builder: &GraphBuilder) -> (usize, usize, usize) {
        let upsample = builder
            .passes
            .iter()
            .rposition(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
            .unwrap();
        let fragment = builder
            .passes
            .iter()
            .position(|pass| pass.kind == RenderPassKind::Fragment)
            .unwrap();
        let composite = builder
            .passes
            .iter()
            .position(|pass| pass.kind == RenderPassKind::Composite)
            .unwrap();
        (upsample, fragment, composite)
    }

    fn assert_rejected(
        mut builder: GraphBuilder,
        mutate: impl FnOnce(&mut GraphBuilder, usize, usize, usize),
    ) {
        let (upsample, fragment, composite) = indices(&builder);
        mutate(&mut builder, upsample, fragment, composite);
        assert!(terminal_kawase_tail_rewrite(&builder, upsample, fragment, composite).is_none());
    }

    assert_rejected(candidate_builder(), |builder, _, fragment, _| {
        builder.passes[fragment].stage = Some(EffectNodeKind::CustomFragment(CustomFragmentSpec {
            shader: ShaderModuleId::new(9_001).unwrap(),
            declared_footprint: EffectFootprint::symmetric(1),
            uniforms: Vec::new(),
            auxiliary_inputs: Vec::new(),
        }));
    });
    assert_rejected(candidate_builder(), |builder, _, fragment, _| {
        builder.passes[fragment].stage = Some(EffectNodeKind::Blend(BlendSpec {
            mode: BlendMode::SourceOver,
            opacity: 1.0,
        }));
    });
    assert_rejected(candidate_builder(), |builder, _, fragment, _| {
        builder.passes[fragment].stage = Some(EffectNodeKind::Mask(MaskSpec {
            mode: MaskMode::Alpha,
        }));
    });
    assert_rejected(candidate_builder(), |builder, _, fragment, _| {
        let input = builder.passes[fragment].inputs[0];
        builder.passes[fragment].inputs.push(input);
    });
    assert_rejected(candidate_builder(), |builder, _, _, composite| {
        let input = builder.passes[composite].inputs[0];
        builder.passes[composite].inputs.push(input);
    });
    assert_rejected(candidate_builder(), |builder, _, _, composite| {
        builder.passes[composite].kind = RenderPassKind::OutputPostProcess;
    });
    assert_rejected(candidate_builder(), |builder, _, fragment, _| {
        builder.passes[fragment].instance = EffectInstanceId::new(2).unwrap();
    });
    assert_rejected(candidate_builder(), |builder, _, fragment, _| {
        builder.passes[fragment].anchor = EffectAnchor::AfterSurface(19);
    });
    assert_rejected(candidate_builder(), |builder, _, fragment, _| {
        builder.passes[fragment].anchor_scope = EffectAnchorScope::Surface;
    });
    assert_rejected(candidate_builder(), |builder, _, _, composite| {
        builder.passes[composite].visual_group = Some(VisualGroupId::new(99).unwrap());
    });
    assert_rejected(candidate_builder(), |builder, upsample, _, _| {
        let retained = builder.passes[upsample].inputs[0];
        builder.textures[usize::from(retained.get() - 1)].domain =
            EffectRect::new(1, 0, 300, 200).unwrap();
    });
    assert_rejected(candidate_builder(), |builder, upsample, _, _| {
        let output = builder.passes[upsample].output.unwrap();
        builder.textures[usize::from(output.get() - 1)].working_space =
            EffectWorkingSpace::OutputEncodedSrgb;
    });
    assert_rejected(candidate_builder(), |builder, _, fragment, _| {
        builder.passes[fragment].color_conversion = EffectColorConversion::EncodeLinearToSrgb;
    });
    assert_rejected(candidate_builder(), |builder, upsample, _, _| {
        builder.passes[upsample].blur_radius = None;
    });
    assert_rejected(candidate_builder(), |builder, upsample, _, _| {
        builder.passes[upsample].blur_radius = Some(f32::NAN);
    });
    assert_rejected(candidate_builder(), |builder, upsample, _, _| {
        let output = builder.passes[upsample].output.unwrap();
        let mut extra_consumer = builder.passes[upsample].clone();
        extra_consumer.inputs = vec![output];
        builder.passes.push(extra_consumer);
    });
    assert_rejected(candidate_builder(), |builder, _, fragment, _| {
        let output = builder.passes[fragment].output.unwrap();
        let mut extra_consumer = builder.passes[fragment].clone();
        extra_consumer.inputs = vec![output];
        builder.passes.push(extra_consumer);
    });
    assert_rejected(candidate_builder(), |builder, upsample, fragment, _| {
        let retained = builder.passes[upsample].inputs[0];
        let output = builder.passes[upsample].output.unwrap();
        builder.passes[fragment].inputs[0] = retained;
        assert_ne!(retained, output);
    });

    let mut coverage_builder = candidate_builder();
    let (upsample, fragment, composite) = indices(&coverage_builder);
    coverage_builder.passes[composite].coverage = Some(EffectCoverage {
        blur_level: 0,
        liquid_glass: 0.0,
        glass_style: Default::default(),
        opacity: 1.0,
        rounded_rect: Some(EffectCoverageRoundedRect {
            x: 2.0,
            y: 3.0,
            width: 180.0,
            height: 120.0,
            radius: 9.0,
        }),
        triangle: None,
    });
    let coverage = coverage_builder.passes[composite].coverage.clone();
    let rewrite = terminal_kawase_tail_rewrite(&coverage_builder, upsample, fragment, composite)
        .expect("final Composite coverage stays eligible");
    assert_eq!(coverage_builder.passes[composite].coverage, coverage);
    assert_eq!(rewrite.composite_index, composite);
}

#[test]
fn fused_composite_input_region_matches_the_virtual_legacy_tail() {
    assert_fused_input_region_matches_the_legacy_tail(0.0);
}

/// The refracting rim reads the backdrop away from the pixel it writes, so a
/// partial repaint must demand that much more of the fused input.
#[test]
fn fused_liquid_glass_input_region_includes_the_lens_reach() {
    assert_fused_input_region_matches_the_legacy_tail(1.0);
}

fn assert_fused_input_region_matches_the_legacy_tail(glass: f32) {
    let output_bounds = EffectRect::new(0, 0, 1_200, 900).unwrap();
    for (domain, repairs) in [
        (
            EffectRect::new(101, 77, 80, 60).unwrap(),
            vec![
                EffectRect::new(138, 104, 4, 4).unwrap(),
                EffectRect::new(101, 77, 3, 3).unwrap(),
                EffectRect::new(178, 77, 3, 3).unwrap(),
                EffectRect::new(101, 134, 3, 3).unwrap(),
                EffectRect::new(178, 134, 3, 3).unwrap(),
                EffectRect::new(139, 77, 4, 3).unwrap(),
                EffectRect::new(139, 134, 4, 3).unwrap(),
                EffectRect::new(101, 105, 3, 4).unwrap(),
                EffectRect::new(178, 105, 3, 4).unwrap(),
            ],
        ),
        (
            EffectRect::new(607, 403, 83, 61).unwrap(),
            vec![
                EffectRect::new(647, 430, 4, 4).unwrap(),
                EffectRect::new(607, 403, 3, 3).unwrap(),
                EffectRect::new(687, 403, 3, 3).unwrap(),
                EffectRect::new(607, 461, 3, 3).unwrap(),
                EffectRect::new(687, 461, 3, 3).unwrap(),
                EffectRect::new(648, 403, 4, 3).unwrap(),
                EffectRect::new(648, 461, 4, 3).unwrap(),
                EffectRect::new(607, 431, 3, 4).unwrap(),
                EffectRect::new(687, 431, 3, 4).unwrap(),
            ],
        ),
    ] {
        let mut scene = synthesized_builtin_blur_scene(1).0;
        scene.instances[0].region = EffectRegion::from_rect(domain);
        scene.instances[0].target_bounds = domain;
        if glass > 0.0 {
            scene.instances[0].coverage = Some(crate::effects::EffectCoverage {
                blur_level: 0,
                liquid_glass: glass,
                glass_style: Default::default(),
                opacity: 1.0,
                rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                    x: domain.x as f64,
                    y: domain.y as f64,
                    width: domain.width as f64,
                    height: domain.height as f64,
                    radius: 16.0,
                }),
                triangle: None,
            });
        }
        let registry = EffectRegistry::with_builtin_background_blur();
        let source_damage = EffectRegion::empty();
        let options = |enabled| FrameExecutionCompileOptions {
            precomputed_window_blur: false,
            terminal_kawase_fusion: enabled,
            checkpoint_dependency_pruning: false,
            shell_backdrop_static: false,
        };
        let off = compile_frame_execution_variants_with_options(
            &scene,
            &source_damage,
            output_bounds,
            &registry,
            options(false),
        )
        .unwrap();
        let on = compile_frame_execution_variants_with_options(
            &scene,
            &source_damage,
            output_bounds,
            &registry,
            options(true),
        )
        .unwrap();
        let FrameExecutionPlan::EffectGraph(off) = off.exact else {
            panic!("legacy graph exists");
        };
        let FrameExecutionPlan::EffectGraph(on) = on.exact else {
            panic!("fused graph exists");
        };
        let final_composite = off
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Composite)
            .unwrap();
        let legacy_fragment = off
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Fragment)
            .unwrap();
        let final_upsample = off
            .passes
            .iter()
            .rev()
            .find(|pass| pass.kind == RenderPassKind::DualKawaseUpsample)
            .unwrap();
        let output_plan = off
            .textures
            .iter()
            .find(|texture| texture.source == GraphTextureSource::Output)
            .unwrap();
        let fragment_output = off
            .textures
            .iter()
            .find(|texture| texture.id == legacy_fragment.output.unwrap())
            .unwrap();
        let upsample_output = off
            .textures
            .iter()
            .find(|texture| texture.id == final_upsample.output.unwrap())
            .unwrap();
        let retained_input = off
            .textures
            .iter()
            .find(|texture| texture.id == final_upsample.inputs[0])
            .unwrap();
        let fused_composite = on
            .passes
            .iter()
            .find(|pass| pass.kind == RenderPassKind::Composite)
            .unwrap();
        let fused_input = on
            .textures
            .iter()
            .find(|texture| texture.id == fused_composite.inputs[0])
            .unwrap();
        let fused_output = on
            .textures
            .iter()
            .find(|texture| texture.source == GraphTextureSource::Output)
            .unwrap();
        assert_eq!(on.stats.terminal_blur_fusions, 1);
        assert_eq!(
            fused_composite
                .coverage
                .as_ref()
                .is_some_and(|coverage| coverage.glass_reach() > 0),
            glass > 0.0
        );

        let mut demands = repairs
            .iter()
            .map(|repair| EffectRegion::from_rect(*repair))
            .collect::<Vec<_>>();
        demands
            .push(EffectRegion::from_rect(repairs[0]).union(&EffectRegion::from_rect(repairs[4])));
        for demand in demands {
            let composite_input =
                required_input_region(final_composite, &demand, output_plan, fragment_output)
                    .unwrap();
            let fragment_input = required_input_region(
                legacy_fragment,
                &composite_input,
                fragment_output,
                upsample_output,
            )
            .unwrap();
            let legacy_required = required_input_region(
                final_upsample,
                &fragment_input,
                upsample_output,
                retained_input,
            )
            .unwrap();
            let fused_required =
                required_input_region(fused_composite, &demand, fused_output, fused_input).unwrap();
            // The former "single logical radius must not replace the chain"
            // guard assumed the old 2 + 8 * blur radius. At the half-texel
            // radius the single-radius mapping can coincide with the legacy
            // chain for this demand, so only the equality invariant is kept.
            assert_eq!(
                fused_required, legacy_required,
                "fused footprint differs for domain {domain:?}, demand {demand:?}"
            );
            for policy in [
                EffectDemandPlannerPolicy::Legacy,
                EffectDemandPlannerPolicy::Regional,
            ] {
                let planned =
                    plan_effect_execution_demand_with_policy(&on, &demand, false, false, policy);
                let demanded_composite = planned
                    .pass_output_region(fused_composite.id)
                    .expect("both planners demand the final Composite");
                let required = required_input_region(
                    fused_composite,
                    demanded_composite,
                    fused_output,
                    fused_input,
                )
                .expect("fused Composite maps its required input");
                let producer = on
                    .passes
                    .iter()
                    .find(|pass| pass.output == Some(fused_input.id))
                    .expect("retained half-resolution texture has a producer");
                let produced = planned
                    .pass_output_region(producer.id)
                    .expect("both planners demand the retained texture producer");
                assert!(
                    required.subtract(produced).is_empty(),
                    "{policy:?} planner under-selected the fused input for {domain:?} / {demand:?}"
                );
            }
        }
    }
}
