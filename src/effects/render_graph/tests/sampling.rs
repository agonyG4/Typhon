use super::*;

#[test]
fn frame_1721_rasterized_downsample_output_requires_produced_row_747() {
    let input = sampling_texture(
        1,
        GraphTextureSource::CapturedScene,
        EffectRect::new(145, 148, 1112, 873).unwrap(),
        1112,
        873,
    );
    let output = sampling_texture(
        2,
        GraphTextureSource::Intermediate,
        EffectRect::new(145, 148, 1112, 873).unwrap(),
        556,
        437,
    );
    let pass = sampling_pass(
        2,
        RenderPassKind::DualKawaseDownsample,
        input.id,
        output.id,
        4.0,
    );
    let demanded_output = EffectRegion::from_rect(EffectRect::new(647, 901, 610, 120).unwrap());
    let output_coverage = logical_rect_to_physical_coverage(demanded_output.rects()[0], &output)
        .expect("frame-1721 demand rasterizes");

    assert_eq!(
        output_coverage,
        GraphTexturePhysicalRect {
            left: 251,
            top: 376,
            right: 556,
            bottom: 437,
        }
    );
    let sampled_row = (((f64::from(output_coverage.top) + 0.5) * f64::from(input.height)
        / f64::from(output.height))
        - 0.5
        - 4.0)
        .floor() as u32;
    assert_eq!(
        sampled_row, 747,
        "row 376's negative Kawase tap reaches row 747"
    );

    let planned = required_input_region(&pass, &demanded_output, &output, &input)
        .expect("frame-1721 demand maps to a producer region");
    let planned_physical_top = planned
        .rects()
        .iter()
        .filter_map(|rect| logical_rect_to_physical_coverage(*rect, &input))
        .map(|coverage| coverage.top)
        .min()
        .expect("planned producer region is non-empty");
    let planned_physical_left = planned
        .rects()
        .iter()
        .filter_map(|rect| logical_rect_to_physical_coverage(*rect, &input))
        .map(|coverage| coverage.left)
        .min()
        .expect("planned producer region is non-empty");
    assert_eq!(planned_physical_top, 747);
    assert!(
        physical_region_contains(&planned, &input, planned_physical_left, sampled_row),
        "every texel sampled by rasterized row {} must be produced; planned producer coverage starts at physical row {planned_physical_top}, leaving row {sampled_row} undefined",
        output_coverage.top
    );
}

#[test]
fn raster_aware_kawase_demand_covers_exhaustive_edge_oracle() {
    for input_width in 1..=16 {
        for input_height in 1..=16 {
            assert_sample_coverage(
                RenderPassKind::DualKawaseDownsample,
                input_width,
                input_height,
                input_width.div_ceil(2),
                input_height.div_ceil(2),
                (145, 148),
                (145, 148),
                false,
            );
        }
    }

    for (input_width, input_height, output_width, output_height) in [
        (1112, 873, 556, 437),
        (1112, 873, 278, 219),
        (873, 437, 437, 219),
        (437, 321, 219, 161),
        (321, 181, 161, 91),
        (321, 181, 81, 46),
        (181, 91, 91, 46),
    ] {
        assert_sample_coverage(
            RenderPassKind::DualKawaseDownsample,
            input_width,
            input_height,
            output_width,
            output_height,
            (145, 148),
            (145, 148),
            false,
        );
    }

    for (input_width, input_height, output_width, output_height) in [
        (1, 1, 2, 2),
        (2, 3, 4, 6),
        (81, 46, 161, 91),
        (219, 161, 437, 321),
        (437, 219, 873, 437),
    ] {
        assert_sample_coverage(
            RenderPassKind::DualKawaseUpsample,
            input_width,
            input_height,
            output_width,
            output_height,
            (145, 148),
            (145, 148),
            false,
        );
    }
}

#[test]
fn scaled_blur_graph_uses_raster_aware_dimensions_for_odd_domains() {
    let domain = EffectRect::new(145, 148, 321, 181).unwrap();
    let (scene, registry) = blur_scene_with_region_and_scale(EffectRegion::from_rect(domain), 0.5);
    let FrameExecutionPlan::EffectGraph(graph) =
        compile_frame_execution_plan(&scene, &EffectRegion::from_rect(domain), domain, &registry)
            .unwrap()
    else {
        panic!("scaled blur must compile to an effect graph");
    };
    let blur_dimensions = graph
        .passes
        .iter()
        .filter(|pass| {
            matches!(
                pass.kind,
                RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
            )
        })
        .map(|pass| {
            let output = graph
                .textures
                .iter()
                .find(|texture| texture.id == pass.output.unwrap())
                .expect("scaled blur pass output texture");
            (pass.kind, output.width, output.height)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        blur_dimensions,
        vec![
            (RenderPassKind::DualKawaseDownsample, 81, 46),
            (RenderPassKind::DualKawaseDownsample, 41, 23),
            (RenderPassKind::DualKawaseUpsample, 81, 46),
            (RenderPassKind::DualKawaseUpsample, 161, 91),
        ]
    );
}

#[test]
fn raster_aware_logical_mapping_covers_translated_non_unit_scale_oracle() {
    for kind in [RenderPassKind::NormalizeInput, RenderPassKind::Composite] {
        assert_sample_coverage(kind, 5, 4, 8, 6, (0, 0), (13, 17), true);
        assert_sample_coverage(kind, 7, 5, 11, 9, (0, 0), (145, 148), true);
    }
}

#[test]
fn odd_blur_dimensions_round_outward_and_clip_to_capture_domain() {
    let visible = EffectRegion::from_rect(EffectRect::new(101, 79, 321, 181).unwrap());
    let (scene, registry) = blur_scene_with_region(visible.clone());
    let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
        &scene,
        &visible,
        EffectRect::new(0, 0, 1920, 1080).unwrap(),
        &registry,
    )
    .unwrap() else {
        panic!("odd-sized blur must compile to an effect graph");
    };
    let repair = EffectRegion::from_rect(EffectRect::new(180, 120, 9, 7).unwrap());
    let demand = plan_effect_execution_demand(&graph, &repair, false);
    let capture_pass = graph
        .passes
        .iter()
        .find(|pass| pass.kind == RenderPassKind::SceneCapture)
        .expect("blur capture pass");
    let capture_texture = graph
        .textures
        .iter()
        .find(|texture| texture.id == capture_pass.output.unwrap())
        .expect("blur capture texture");
    let capture_demand = demand
        .pass_output_region(capture_pass.id)
        .expect("capture demand");
    assert!(capture_demand.rects().iter().all(|rect| {
        rect.x >= capture_texture.domain.x
            && rect.y >= capture_texture.domain.y
            && rect.right() <= capture_texture.domain.right()
            && rect.bottom() <= capture_texture.domain.bottom()
    }));
    assert!(demand.plan_stats().max_pass_region_rect_count <= MAX_EFFECT_REGION_RECTS);
}

#[test]
fn translated_domains_preserve_relative_pass_demand() {
    let first_visible = EffectRegion::from_rect(EffectRect::new(100, 80, 320, 180).unwrap());
    let second_visible = translated_region(&first_visible, 400, 220);
    let (first_scene, registry) = blur_scene_with_region(first_visible.clone());
    let (second_scene, _) = blur_scene_with_region(second_visible.clone());
    let output_bounds = EffectRect::new(0, 0, 1920, 1080).unwrap();
    let FrameExecutionPlan::EffectGraph(first_graph) =
        compile_frame_execution_plan(&first_scene, &first_visible, output_bounds, &registry)
            .unwrap()
    else {
        panic!("first blur must compile to an effect graph");
    };
    let FrameExecutionPlan::EffectGraph(second_graph) =
        compile_frame_execution_plan(&second_scene, &second_visible, output_bounds, &registry)
            .unwrap()
    else {
        panic!("translated blur must compile to an effect graph");
    };
    let first_repair = EffectRegion::from_rect(EffectRect::new(120, 100, 12, 10).unwrap());
    let second_repair = translated_region(&first_repair, 400, 220);
    let first_demand = plan_effect_execution_demand(&first_graph, &first_repair, false);
    let second_demand = plan_effect_execution_demand(&second_graph, &second_repair, false);
    assert_eq!(first_graph.passes.len(), second_graph.passes.len());
    for (first_pass, second_pass) in first_graph.passes.iter().zip(&second_graph.passes) {
        let first_region = first_demand.pass_output_region(first_pass.id).unwrap();
        let second_region = second_demand.pass_output_region(second_pass.id).unwrap();
        assert_eq!(
            relative_rects(first_region, 0, 0),
            relative_rects(second_region, 400, 220)
        );
    }
}

#[test]
fn fragmented_pass_demand_stays_within_effect_region_bound() {
    let (scene, registry) = blur_scene();
    let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
        &scene,
        &EffectRegion::empty(),
        EffectRect::new(0, 0, 1920, 1080).unwrap(),
        &registry,
    )
    .unwrap() else {
        panic!("visible blur must compile to an effect graph");
    };
    let mut repair = EffectRegion::empty();
    for index in 0..MAX_EFFECT_REGION_RECTS {
        repair.push(
            EffectRect::new(
                110 + (index as i32 % 16) * 12,
                90 + (index as i32 / 16) * 12,
                4,
                4,
            )
            .unwrap(),
        );
    }
    let demand = plan_effect_execution_demand(&graph, &repair, false);

    assert!(
        demand
            .passes
            .iter()
            .all(|pass| pass.output_region.rects().len() <= MAX_EFFECT_REGION_RECTS)
    );
    assert!(demand.plan_stats().max_pass_region_rect_count <= MAX_EFFECT_REGION_RECTS);
    assert!(demand.plan_stats().pass_dependency_propagations <= graph.passes.len() * 2);
}

#[test]
fn transitive_backdrop_dependencies_keep_the_earliest_effect_live() {
    let (scene, registry) = blur_scene();
    let mut first = scene.instances[0].clone();
    first.region = EffectRegion::from_rect(EffectRect::new(100, 80, 20, 180).unwrap());
    first.target_bounds = first.region.bounding_rect().unwrap();
    let mut second = first.clone();
    second.id = EffectInstanceId::new(2).unwrap();
    second.region = EffectRegion::from_rect(EffectRect::new(190, 80, 20, 180).unwrap());
    second.target_bounds = second.region.bounding_rect().unwrap();
    let mut third = second.clone();
    third.id = EffectInstanceId::new(3).unwrap();
    third.region = EffectRegion::from_rect(EffectRect::new(280, 80, 20, 180).unwrap());
    third.target_bounds = third.region.bounding_rect().unwrap();
    let scene = ResolvedEffectScene::new(1, vec![first, second, third]);
    let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
        &scene,
        &EffectRegion::empty(),
        EffectRect::new(0, 0, 1920, 1080).unwrap(),
        &registry,
    )
    .unwrap() else {
        panic!("visible effects must compile to an effect graph");
    };

    // The adjacent 70 px gaps are inside the 88 px conservative radius;
    // C's capture starts 72 px beyond A's right edge.
    let first_id = EffectInstanceId::new(1).unwrap();
    let second_id = EffectInstanceId::new(2).unwrap();
    assert_eq!(graph.instances[1].dependencies, vec![first_id]);
    assert_eq!(graph.instances[2].dependencies, vec![second_id]);
    let demand = plan_effect_execution_demand(
        &graph,
        &EffectRegion::from_rect(EffectRect::new(280, 80, 20, 180).unwrap()),
        false,
    );
    assert_eq!(demand.instances.len(), 3);
}

#[test]
fn texture_edges_match_wide_reference_at_kawase_levels_and_extremes() {
    for source in [1, 2, 437, 873, 1920, 3841, u32::MAX] {
        for target in [
            1,
            source,
            source.div_ceil(2),
            source.saturating_mul(2),
            u32::MAX,
        ] {
            for edge in [0, 1, source / 2, source - 1, source] {
                let n = u128::from(edge) * u128::from(target);
                let d = u128::from(source);
                assert_eq!(
                    scale_texture_edge(edge, target, source, false),
                    (n / d) as u32
                );
                assert_eq!(
                    scale_texture_edge(edge, target, source, true),
                    n.div_ceil(d) as u32
                );
            }
        }
    }
}
