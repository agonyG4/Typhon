use super::*;

pub(super) fn blur_scene() -> (ResolvedEffectScene, EffectRegistry) {
    blur_scene_with_region(EffectRegion::from_rect(
        EffectRect::new(100, 80, 320, 180).unwrap(),
    ))
}

pub(super) fn expected_conservative_capture_domain(
    registry: &EffectRegistry,
    program: EffectProgramId,
    region: &EffectRegion,
    output_bounds: EffectRect,
) -> EffectRect {
    let footprint = registry
        .get(program)
        .expect("blur program is registered")
        .aggregate_footprint;
    let effect_bounds = region.bounding_rect().expect("blur region is non-empty");
    let output_left = i64::from(output_bounds.x);
    let output_top = i64::from(output_bounds.y);
    let output_right = output_left + i64::from(output_bounds.width);
    let output_bottom = output_top + i64::from(output_bounds.height);
    let left = (i64::from(effect_bounds.x) - i64::from(footprint.sample_radius_x)).max(output_left);
    let top = (i64::from(effect_bounds.y) - i64::from(footprint.sample_radius_y)).max(output_top);
    let right = (i64::from(effect_bounds.x)
        + i64::from(effect_bounds.width)
        + i64::from(footprint.sample_radius_x))
    .min(output_right);
    let bottom = (i64::from(effect_bounds.y)
        + i64::from(effect_bounds.height)
        + i64::from(footprint.sample_radius_y))
    .min(output_bottom);
    assert!(
        right > left && bottom > top,
        "capture intersects output bounds"
    );
    EffectRect::new(
        i32::try_from(left).expect("capture x fits i32"),
        i32::try_from(top).expect("capture y fits i32"),
        u32::try_from(right - left).expect("capture width fits u32"),
        u32::try_from(bottom - top).expect("capture height fits u32"),
    )
    .expect("capture domain is valid")
}

pub(super) fn blur_scene_with_region(
    region: EffectRegion,
) -> (ResolvedEffectScene, EffectRegistry) {
    blur_scene_with_region_and_scale(region, 1.0)
}

pub(super) fn blur_scene_with_region_and_scale(
    region: EffectRegion,
    scale: f32,
) -> (ResolvedEffectScene, EffectRegistry) {
    let source = EffectNodeId::new(1).unwrap();
    let blur = EffectNodeId::new(2).unwrap();
    let program = EffectProgram {
        id: EffectProgramId::new(1).unwrap(),
        nodes: vec![
            EffectNode::source(source, EffectSource::Backdrop),
            EffectNode::dual_kawase(
                blur,
                source,
                DualKawaseBlurSpec::new(4.0, 2, scale).unwrap(),
            ),
        ],
        output: blur,
        working_space: EffectWorkingSpace::LinearSrgb,
        alpha_mode: EffectAlphaMode::Opaque,
        outsets: EffectOutsets::ZERO,
        frame_demand: EffectFrameDemand::OnDamage,
        failure_policy: EffectFailurePolicy::Passthrough,
    };
    let validated = validate_effect_program(program).unwrap();
    let mut registry = EffectRegistry::empty();
    registry.insert(validated).unwrap();
    let instance = ResolvedEffectInstance {
        stable_backdrop_signature: None,
        composite_opacity: None,
        id: EffectInstanceId::new(1).unwrap(),
        program: EffectProgramId::new(1).unwrap(),
        anchor: EffectAnchor::BeforeSurface(1),
        target_bounds: region.bounding_rect().unwrap(),
        region,
        parameter_block: EffectParameterBlock::default(),
        coverage: None,
        signature: 7,
        frame_demand: EffectFrameDemand::OnDamage,
        visual_group: None,
        anchor_scope: EffectAnchorScope::VisualGroup,
        backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
        scene_order: EffectSceneOrder::for_anchor(EffectAnchor::BeforeSurface(1)),
    };
    (ResolvedEffectScene::new(1, vec![instance]), registry)
}

pub(super) fn separated_blur_scene() -> (ResolvedEffectScene, EffectRegistry) {
    let (scene, registry) = blur_scene();
    let first = scene.instances[0].clone();
    let mut second = first.clone();
    second.id = EffectInstanceId::new(2).unwrap();
    second.region = EffectRegion::from_rect(EffectRect::new(1200, 80, 320, 180).unwrap());
    second.target_bounds = second.region.bounding_rect().unwrap();
    (ResolvedEffectScene::new(1, vec![first, second]), registry)
}

pub(super) fn test_instance(
    program: EffectProgramId,
    id: u64,
    region: EffectRegion,
) -> ResolvedEffectInstance {
    ResolvedEffectInstance {
        stable_backdrop_signature: None,
        composite_opacity: None,
        id: EffectInstanceId::new(id).expect("test instance id is non-zero"),
        program,
        anchor: EffectAnchor::OutputPostProcess,
        target_bounds: region.bounding_rect().expect("test effect bounds"),
        region,
        parameter_block: EffectParameterBlock::default(),
        coverage: None,
        signature: id,
        frame_demand: EffectFrameDemand::OnDamage,
        visual_group: None,
        anchor_scope: EffectAnchorScope::VisualGroup,
        backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
        scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
    }
}

pub(super) fn target_content_registry() -> EffectRegistry {
    let source = EffectNodeId::new(1).unwrap();
    let program = validate_effect_program(EffectProgram {
        id: EffectProgramId::new(14).unwrap(),
        nodes: vec![EffectNode::source(source, EffectSource::TargetContent)],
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
    registry
}

pub(super) fn synthesized_builtin_blur_scene(
    count: usize,
) -> (ResolvedEffectScene, EffectRegistry) {
    let program = builtin_background_blur_program();
    let program_id = program.program.id;
    let mut registry = EffectRegistry::empty();
    registry.insert(program).unwrap();
    let mut instances = Vec::with_capacity(count);
    for index in 0..count {
        let id = u64::try_from(index + 1).unwrap();
        let surface = u32::try_from(index + 10).unwrap();
        let region = EffectRegion::from_rect(
            EffectRect::new(30 + i32::try_from(index).unwrap() * 120, 40, 80, 60).unwrap(),
        );
        instances.push(ResolvedEffectInstance {
            stable_backdrop_signature: None,
            composite_opacity: None,
            id: EffectInstanceId::new(id).unwrap(),
            program: program_id,
            anchor: EffectAnchor::BeforeSurface(surface),
            target_bounds: region.bounding_rect().unwrap(),
            region,
            parameter_block: EffectParameterBlock::default(),
            coverage: None,
            signature: id,
            frame_demand: EffectFrameDemand::OnDamage,
            visual_group: Some(crate::compositor::VisualGroupId::new(1).unwrap()),
            anchor_scope: EffectAnchorScope::VisualGroup,
            backdrop_reuse: crate::compositor::EffectBackdropReuse::PrecomputedWindowCandidate,
            scene_order: EffectSceneOrder {
                group_order: 0,
                surface_order: u32::try_from(index * 10 + 10).unwrap(),
                phase: 0,
            },
        });
    }
    (ResolvedEffectScene::new(1, instances), registry)
}

pub(super) fn full_test_damage(bounds: EffectRect) -> EffectRegion {
    EffectRegion::from_rect(bounds)
}

pub(super) fn fused_local_stage_scene(
    instance_count: usize,
) -> (ResolvedEffectScene, EffectRegistry) {
    let source = EffectNodeId::new(1).unwrap();
    let matrix = EffectNodeId::new(2).unwrap();
    let tint = EffectNodeId::new(3).unwrap();
    let mut nodes = vec![
        EffectNode::source(source, EffectSource::Backdrop),
        EffectNode::color_matrix(
            matrix,
            source,
            ColorMatrixSpec {
                matrix: [
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
                ],
                bias: [0.0; 4],
            },
        )
        .unwrap(),
        EffectNode::tint(tint, matrix, TintSpec::WHITE),
    ];
    let custom = EffectNodeId::new(4).unwrap();
    nodes.push(
        EffectNode::custom_fragment(
            custom,
            tint,
            CustomFragmentSpec {
                shader: ShaderModuleId::new(12).unwrap(),
                declared_footprint: EffectFootprint::symmetric(0),
                uniforms: Vec::new(),
                auxiliary_inputs: Vec::new(),
            },
        )
        .unwrap(),
    );
    let output = custom;
    let program = validate_effect_program(EffectProgram {
        id: EffectProgramId::new(13).unwrap(),
        nodes,
        output,
        working_space: EffectWorkingSpace::LinearSrgb,
        alpha_mode: EffectAlphaMode::Opaque,
        outsets: EffectOutsets::ZERO,
        frame_demand: EffectFrameDemand::OnDamage,
        failure_policy: EffectFailurePolicy::Passthrough,
    })
    .unwrap();
    let mut registry = EffectRegistry::empty();
    registry.insert(program).unwrap();
    let instances = (0..instance_count)
        .map(|index| {
            let region = EffectRegion::from_rect(
                EffectRect::new(10 + (index as i32) * 40, 10, 20, 20).expect("test effect region"),
            );
            ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(u64::try_from(index + 1).expect("test instance id fits"))
                    .expect("test instance id is non-zero"),
                program: EffectProgramId::new(13).unwrap(),
                anchor: EffectAnchor::OutputPostProcess,
                target_bounds: region.bounding_rect().unwrap(),
                region,
                parameter_block: EffectParameterBlock::default(),
                coverage: None,
                signature: u64::try_from(index + 1).expect("test signature fits"),
                frame_demand: EffectFrameDemand::OnDamage,
                visual_group: None,
                anchor_scope: EffectAnchorScope::VisualGroup,
                backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
                scene_order: EffectSceneOrder::for_anchor(EffectAnchor::OutputPostProcess),
            }
        })
        .collect();
    (ResolvedEffectScene::new(1, instances), registry)
}

pub(super) fn lifetime_texture(
    id: u16,
    first_use: Option<u16>,
    last_use: Option<u16>,
    source: GraphTextureSource,
) -> GraphTexturePlan {
    GraphTexturePlan {
        id: GraphTextureId::new(id).expect("test texture id must be non-zero"),
        source,
        width: 1,
        height: 1,
        domain: EffectRect::new(0, 0, 1, 1).expect("test texture domain"),
        working_space: EffectWorkingSpace::LinearSrgb,
        origin: GraphTextureOrigin::BottomLeft,
        first_use: first_use
            .map(|value| GraphPassId::new(value).expect("test pass id must be non-zero")),
        last_use: last_use
            .map(|value| GraphPassId::new(value).expect("test pass id must be non-zero")),
    }
}

pub(super) fn test_pass(id: u16) -> CompiledRenderPass {
    CompiledRenderPass {
        composite_opacity: None,
        id: GraphPassId::new(id).expect("test pass id must be non-zero"),
        kind: RenderPassKind::Fragment,
        final_kawase_upsample: false,
        inputs: Vec::new(),
        output: None,
        damage: EffectRegion::empty(),
        instance: EffectInstanceId::new(1).expect("test instance id must be non-zero"),
        anchor: EffectAnchor::OutputPostProcess,
        blur_radius: None,
        stage: None,
        fused_stages: Vec::new(),
        parameter_block: EffectParameterBlock::default(),
        coverage: None,
        alpha_mode: EffectAlphaMode::Preserve,
        encode_output: false,
        color_conversion: EffectColorConversion::None,
        checkpoint_dependencies: Vec::new(),
        visual_group: None,
        anchor_scope: EffectAnchorScope::VisualGroup,
        visible_clip_fallback: None,
        terminal_kawase: None,
    }
}

pub(super) fn sampling_texture(
    id: u16,
    source: GraphTextureSource,
    domain: EffectRect,
    width: u32,
    height: u32,
) -> GraphTexturePlan {
    GraphTexturePlan {
        id: GraphTextureId::new(id).expect("test texture id must be non-zero"),
        source,
        width,
        height,
        domain,
        working_space: EffectWorkingSpace::LinearSrgb,
        origin: GraphTextureOrigin::BottomLeft,
        first_use: None,
        last_use: None,
    }
}

pub(super) fn sampling_pass(
    id: u16,
    kind: RenderPassKind,
    input: GraphTextureId,
    output: GraphTextureId,
    radius: f32,
) -> CompiledRenderPass {
    let mut pass = test_pass(id);
    pass.kind = kind;
    pass.inputs = vec![input];
    pass.output = Some(output);
    pass.blur_radius = Some(radius);
    pass
}

#[expect(
    clippy::too_many_arguments,
    reason = "the independent oracle spells out each coordinate-space input"
)]
pub(super) fn reference_output_center_to_input_texel(
    output_center: f64,
    output_origin: i32,
    output_domain_size: u32,
    output_size: u32,
    input_origin: i32,
    input_domain_size: u32,
    input_size: u32,
    logical_mapping: bool,
) -> f64 {
    if logical_mapping {
        let logical_position = f64::from(output_origin)
            + output_center * f64::from(output_domain_size) / f64::from(output_size);
        (logical_position - f64::from(input_origin)) * f64::from(input_size)
            / f64::from(input_domain_size)
            - 0.5
    } else {
        output_center * f64::from(input_size) / f64::from(output_size) - 0.5
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the independent oracle spells out each sampling-space input"
)]
pub(super) fn reference_sampled_texels(
    kind: RenderPassKind,
    output_coverage: GraphTexturePhysicalRect,
    output: &GraphTexturePlan,
    input: &GraphTexturePlan,
    radius_x: f64,
    radius_y: f64,
    logical_mapping: bool,
    linear_filter_support: bool,
) -> BTreeSet<(u32, u32)> {
    let offsets = match kind {
        RenderPassKind::DualKawaseDownsample => vec![
            (radius_x, radius_y),
            (-radius_x, -radius_y),
            (radius_x, -radius_y),
            (-radius_x, radius_y),
        ],
        RenderPassKind::DualKawaseUpsample => vec![
            (0.0, 0.0),
            (radius_x, 0.0),
            (-radius_x, 0.0),
            (0.0, radius_y),
            (0.0, -radius_y),
        ],
        _ => vec![(0.0, 0.0)],
    };
    let mut sampled = BTreeSet::new();
    for output_y in output_coverage.top..output_coverage.bottom {
        for output_x in output_coverage.left..output_coverage.right {
            let center_x = reference_output_center_to_input_texel(
                f64::from(output_x) + 0.5,
                output.domain.x,
                output.domain.width,
                output.width,
                input.domain.x,
                input.domain.width,
                input.width,
                logical_mapping,
            );
            let center_y = reference_output_center_to_input_texel(
                f64::from(output_y) + 0.5,
                output.domain.y,
                output.domain.height,
                output.height,
                input.domain.y,
                input.domain.height,
                input.height,
                logical_mapping,
            );
            for (offset_x, offset_y) in &offsets {
                let sample_x = center_x + offset_x;
                let sample_y = center_y + offset_y;
                let base_x = sample_x.floor() as i64;
                let base_y = sample_y.floor() as i64;
                let extra = if linear_filter_support { 1 } else { 0 };
                for x_offset in 0..=extra {
                    for y_offset in 0..=extra {
                        let texel_x = base_x
                            .saturating_add(i64::from(x_offset))
                            .clamp(0, i64::from(input.width - 1))
                            as u32;
                        let texel_y = base_y
                            .saturating_add(i64::from(y_offset))
                            .clamp(0, i64::from(input.height - 1))
                            as u32;
                        sampled.insert((texel_x, texel_y));
                    }
                }
            }
        }
    }
    sampled
}

pub(super) fn physical_region_contains(
    region: &EffectRegion,
    texture: &GraphTexturePlan,
    x: u32,
    y: u32,
) -> bool {
    region.rects().iter().any(|rect| {
        logical_rect_to_physical_coverage(*rect, texture)
            .is_some_and(|coverage| coverage.contains(x, y))
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "coverage sweeps keep dimensions, origins, and mapping explicit"
)]
pub(super) fn assert_sample_coverage(
    kind: RenderPassKind,
    input_width: u32,
    input_height: u32,
    output_width: u32,
    output_height: u32,
    output_origin: (i32, i32),
    input_origin: (i32, i32),
    logical_mapping: bool,
) {
    let input = sampling_texture(
        1,
        GraphTextureSource::CapturedScene,
        EffectRect::new(input_origin.0, input_origin.1, input_width, input_height)
            .expect("input domain"),
        input_width,
        input_height,
    );
    let output = sampling_texture(
        2,
        GraphTextureSource::Intermediate,
        EffectRect::new(output_origin.0, output_origin.1, input_width, input_height)
            .expect("output domain"),
        output_width,
        output_height,
    );
    let radius: f64 = match kind {
        RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample => 4.0,
        _ => 0.0,
    };
    let pass = sampling_pass(1, kind, input.id, output.id, radius as f32);
    let mut xs = if output_width <= 16 {
        (0..output_width).collect()
    } else {
        vec![0, output_width - 1, 1, output_width - 2]
    };
    let mut ys = if output_height <= 16 {
        (0..output_height).collect()
    } else {
        vec![0, output_height - 1, 1, output_height - 2]
    };
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();

    for output_x in xs {
        for output_y in &ys {
            let demanded = physical_coverage_to_logical_rect(
                GraphTexturePhysicalRect {
                    left: output_x,
                    top: *output_y,
                    right: output_x + 1,
                    bottom: *output_y + 1,
                },
                &output,
            )
            .map(EffectRegion::from_rect)
            .expect("edge output pixel has a logical cover");
            let output_coverage = logical_rect_to_physical_coverage(demanded.rects()[0], &output)
                .expect("logical output demand rasterizes");
            let expected = reference_sampled_texels(
                kind,
                output_coverage,
                &output,
                &input,
                radius,
                radius,
                logical_mapping,
                true,
            );
            let required = required_input_region(&pass, &demanded, &output, &input)
                .expect("sampled edge maps to input demand");
            for (sampled_x, sampled_y) in expected {
                assert!(
                    physical_region_contains(&required, &input, sampled_x, sampled_y),
                    "{kind:?} {input_width}x{input_height}->{output_width}x{output_height} at output ({output_x},{output_y}) misses input ({sampled_x},{sampled_y})"
                );
            }
        }
    }
}

pub(super) fn fusion_candidate_builder(additional_input: bool, wrong_input: bool) -> GraphBuilder {
    let bounds = EffectRect::new(0, 0, 16, 16).expect("test bounds");
    let (mut builder, source) = GraphBuilder::new(bounds).expect("test graph builder");
    let first_output = builder
        .add_texture_with_layout(
            GraphTextureSource::Intermediate,
            bounds,
            bounds.width,
            bounds.height,
            EffectWorkingSpace::LinearSrgb,
        )
        .expect("first output texture");
    let second_output = builder
        .add_texture_with_layout(
            GraphTextureSource::Intermediate,
            bounds,
            bounds.width,
            bounds.height,
            EffectWorkingSpace::LinearSrgb,
        )
        .expect("second output texture");
    let unrelated = builder
        .add_texture_with_layout(
            GraphTextureSource::Intermediate,
            bounds,
            bounds.width,
            bounds.height,
            EffectWorkingSpace::LinearSrgb,
        )
        .expect("unrelated input texture");
    let instance = EffectInstanceId::new(1).expect("test instance id");
    let damage = EffectRegion::from_rect(bounds);
    let anchor = EffectAnchor::OutputPostProcess;
    let anchor_scope = EffectAnchorScope::VisualGroup;
    builder
        .add_stage_pass(
            RenderPassKind::Fragment,
            vec![source],
            Some(first_output),
            damage.clone(),
            instance,
            anchor,
            EffectNodeKind::ColorMatrix(ColorMatrixSpec::IDENTITY),
            anchor_scope,
        )
        .expect("first stage pass");
    let second_id = GraphPassId::new(2).expect("test second pass id");
    builder.touch(first_output, second_id);
    let second_inputs = if wrong_input {
        vec![unrelated]
    } else if additional_input {
        vec![first_output, unrelated]
    } else {
        vec![first_output]
    };
    builder
        .add_stage_pass(
            RenderPassKind::Fragment,
            second_inputs,
            Some(second_output),
            damage,
            instance,
            anchor,
            EffectNodeKind::Tint(TintSpec::WHITE),
            anchor_scope,
        )
        .expect("second stage pass");
    builder
}

pub(super) fn brute_force_peak(
    passes: &[CompiledRenderPass],
    textures: &[GraphTexturePlan],
) -> usize {
    passes
        .iter()
        .enumerate()
        .map(|(current_position, _)| {
            textures
                .iter()
                .filter(|texture| {
                    texture.source == GraphTextureSource::Intermediate
                        && texture
                            .first_use
                            .zip(texture.last_use)
                            .is_some_and(|(first, last)| {
                                let first_position = passes
                                    .iter()
                                    .position(|pass| pass.id == first)
                                    .expect("reference lifetime first pass must survive");
                                let last_position = passes
                                    .iter()
                                    .position(|pass| pass.id == last)
                                    .expect("reference lifetime last pass must survive");
                                first_position <= current_position
                                    && current_position <= last_position
                            })
                })
                .count()
        })
        .max()
        .unwrap_or(0)
}

pub(super) fn repeated_region(rect: EffectRect, count: usize) -> EffectRegion {
    let mut region = EffectRegion::empty();
    for _ in 0..count {
        region.push(rect);
    }
    region
}

pub(super) fn region_area(region: &EffectRegion) -> u64 {
    region.rects().iter().fold(0_u64, |total, rect| {
        total.saturating_add(u64::from(rect.width) * u64::from(rect.height))
    })
}

pub(super) fn translated_region(region: &EffectRegion, dx: i32, dy: i32) -> EffectRegion {
    let mut translated = EffectRegion::empty();
    for rect in region.rects() {
        translated.push(
            EffectRect::new(rect.x + dx, rect.y + dy, rect.width, rect.height)
                .expect("translated test rectangle is valid"),
        );
    }
    translated
}

pub(super) fn relative_rects(region: &EffectRegion, dx: i32, dy: i32) -> Vec<EffectRect> {
    region
        .rects()
        .iter()
        .map(|rect| {
            EffectRect::new(rect.x - dx, rect.y - dy, rect.width, rect.height)
                .expect("relative test rectangle is valid")
        })
        .collect()
}

pub(super) fn demand_test_instance(
    id: u64,
    output_influence_region: EffectRegion,
    capture_region: EffectRegion,
    dependencies: Vec<EffectInstanceId>,
) -> CompiledEffectInstance {
    CompiledEffectInstance {
        sample_radius: (0, 0),
        semantic_signature: 0,
        id: EffectInstanceId::new(id).unwrap(),
        frame_demand: EffectFrameDemand::OnDamage,
        output_influence_region,
        capture_region,
        dependencies,
    }
}

pub(super) fn demand_test_graph(instances: Vec<CompiledEffectInstance>) -> CompiledFrameGraph {
    CompiledFrameGraph {
        passes: Vec::new(),
        textures: Vec::new(),
        instances,
        final_damage: EffectRegion::empty(),
        stats: RenderGraphCompileStats::default(),
    }
}

pub(super) fn metadata_test_pass(
    instance: EffectInstanceId,
    inputs: Vec<GraphTextureId>,
    output: Option<GraphTextureId>,
) -> CompiledRenderPass {
    CompiledRenderPass {
        composite_opacity: None,
        id: GraphPassId::new(1).unwrap(),
        kind: RenderPassKind::SceneCapture,
        final_kawase_upsample: false,
        inputs,
        output,
        damage: EffectRegion::empty(),
        instance,
        anchor: EffectAnchor::OutputPostProcess,
        blur_radius: None,
        stage: None,
        fused_stages: Vec::new(),
        parameter_block: EffectParameterBlock::default(),
        coverage: None,
        alpha_mode: EffectAlphaMode::Opaque,
        encode_output: false,
        color_conversion: EffectColorConversion::None,
        checkpoint_dependencies: Vec::new(),
        visual_group: None,
        anchor_scope: EffectAnchorScope::VisualGroup,
        visible_clip_fallback: None,
        terminal_kawase: None,
    }
}

pub(super) fn assert_metadata_issue(
    graph: &CompiledFrameGraph,
    expected_kind: &str,
    expected_instance: Option<u64>,
    expected_dependency: Option<u64>,
    expected_pass: Option<u16>,
    expected_texture: Option<u16>,
) {
    let issue = graph_execution_metadata_issue(graph).expect("fixture is incomplete");
    assert_eq!(issue.kind.as_str(), expected_kind);
    assert_eq!(
        issue.instance_id.map(EffectInstanceId::get),
        expected_instance
    );
    assert_eq!(
        issue.dependency_id.map(EffectInstanceId::get),
        expected_dependency
    );
    assert_eq!(issue.pass_id.map(GraphPassId::get), expected_pass);
    assert_eq!(issue.texture_id.map(GraphTextureId::get), expected_texture);
    assert_eq!(
        graph_execution_metadata_is_complete(graph),
        graph_execution_metadata_issue(graph).is_none()
    );
}

pub(super) fn region_covers_region(container: &EffectRegion, required: &EffectRegion) -> bool {
    if required.is_empty() {
        return true;
    }
    if required.bounding_rect().is_none() {
        return false;
    }
    required.rects().iter().all(|rect| {
        let right = rect.right().saturating_sub(1);
        let bottom = rect.bottom().saturating_sub(1);
        [
            (rect.x, rect.y),
            (right, rect.y),
            (rect.x, bottom),
            (right, bottom),
        ]
        .into_iter()
        .all(|(x, y)| container.contains_point(x, y))
    })
}

pub(super) fn region_is_subset_of(region: &EffectRegion, clip: &EffectRegion) -> bool {
    region.rects().iter().all(|rect| {
        (rect.y..rect.bottom()).all(|y| (rect.x..rect.right()).all(|x| clip.contains_point(x, y)))
    })
}

pub(super) fn semantically_equal_regions(left: &EffectRegion, right: &EffectRegion) -> bool {
    left.subtract(right).is_empty() && right.subtract(left).is_empty()
}

pub(super) fn causal_blur_graph(regions: &[EffectRect]) -> CompiledFrameGraph {
    let (_, registry) = blur_scene();
    let program_id = EffectProgramId::new(1).unwrap();
    causal_blur_graph_with_programs(regions, &vec![program_id; regions.len()], &registry)
}

pub(super) fn causal_blur_graph_with_radii(
    regions: &[EffectRect],
    radii: &[f32],
) -> CompiledFrameGraph {
    assert_eq!(regions.len(), radii.len());
    let mut registry = EffectRegistry::empty();
    for (index, radius) in radii.iter().copied().enumerate() {
        let id = u64::try_from(index + 1).unwrap();
        let source = EffectNodeId::new(1).unwrap();
        let blur = EffectNodeId::new(2).unwrap();
        let program = EffectProgram {
            id: EffectProgramId::new(id).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::Backdrop),
                EffectNode::dual_kawase(
                    blur,
                    source,
                    DualKawaseBlurSpec::new(radius, 2, 1.0).unwrap(),
                ),
            ],
            output: blur,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Opaque,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        };
        registry
            .insert(validate_effect_program(program).unwrap())
            .unwrap();
    }
    let program_ids = (1..=regions.len())
        .map(|id| EffectProgramId::new(u64::try_from(id).unwrap()).unwrap())
        .collect::<Vec<_>>();
    causal_blur_graph_with_programs(regions, &program_ids, &registry)
}

pub(super) fn causal_blur_graph_with_programs(
    regions: &[EffectRect],
    program_ids: &[EffectProgramId],
    registry: &EffectRegistry,
) -> CompiledFrameGraph {
    assert_eq!(regions.len(), program_ids.len());
    let instances = regions
        .iter()
        .copied()
        .enumerate()
        .map(|(index, rect)| {
            let id = u64::try_from(index + 1).unwrap();
            let surface = u32::try_from(index + 1).unwrap();
            ResolvedEffectInstance {
                stable_backdrop_signature: None,
                composite_opacity: None,
                id: EffectInstanceId::new(id).unwrap(),
                program: program_ids[index],
                anchor: EffectAnchor::BeforeSurface(surface),
                target_bounds: rect,
                region: EffectRegion::from_rect(rect),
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
        })
        .collect();
    let scene = ResolvedEffectScene::new(1, instances);
    let FrameExecutionPlan::EffectGraph(graph) = compile_frame_execution_plan(
        &scene,
        &EffectRegion::empty(),
        EffectRect::new(0, 0, 1920, 1080).unwrap(),
        registry,
    )
    .unwrap() else {
        panic!("visible blur effects must compile to an effect graph");
    };
    graph
}

pub(super) fn compile_terminal_fusion_variant(
    count: usize,
    bounds: EffectRect,
    enabled: bool,
) -> CompiledFrameGraph {
    let (scene, registry) = synthesized_builtin_blur_scene(count);
    let variants = compile_frame_execution_variants_with_options(
        &scene,
        &full_test_damage(bounds),
        bounds,
        &registry,
        FrameExecutionCompileOptions {
            precomputed_window_blur: false,
            terminal_kawase_fusion: enabled,
            checkpoint_dependency_pruning: false,
            shell_backdrop_static: false,
        },
    )
    .expect("terminal-fusion graph compiles");
    let FrameExecutionPlan::EffectGraph(graph) = variants.exact else {
        panic!("visible built-in blur compiles to a graph");
    };
    graph
}
