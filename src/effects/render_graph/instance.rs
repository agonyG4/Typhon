use super::*;

pub(super) struct InstanceCompilePlan<'a> {
    pub(super) capture_damage: &'a EffectRegion,
    pub(super) output_damage: &'a EffectRegion,
    pub(super) output_bounds: EffectRect,
    pub(super) checkpoint_dependencies: &'a [GraphPassId],
    pub(super) output_clip_fallback: Option<EffectRegionClipFallback>,
    pub(super) precomputed_backdrop: bool,
    pub(super) shared_blur: Option<DualKawaseBlurSpec>,
}

fn resolve_output(
    outputs: &[Option<GraphTextureId>; MAX_EFFECT_PROGRAM_NODES],
    slot: usize,
    node: EffectNodeId,
) -> Result<GraphTextureId, RenderGraphCompileError> {
    outputs
        .get(slot)
        .copied()
        .flatten()
        .ok_or(RenderGraphCompileError::InvalidGraph(
            EffectValidationError::MissingInputNode(node),
        ))
}

fn store_output(
    outputs: &mut [Option<GraphTextureId>; MAX_EFFECT_PROGRAM_NODES],
    slot: usize,
    texture: GraphTextureId,
) -> Result<(), RenderGraphCompileError> {
    let output = outputs
        .get_mut(slot)
        .ok_or(RenderGraphCompileError::InvalidGraph(
            EffectValidationError::MissingOutputNode,
        ))?;
    *output = Some(texture);
    Ok(())
}

pub(super) fn compile_instance(
    builder: &mut GraphBuilder,
    output_texture: GraphTextureId,
    instance: &ResolvedEffectInstance,
    program: &ValidatedEffectProgram,
    plan: InstanceCompilePlan<'_>,
) -> Result<GraphPassId, RenderGraphCompileError> {
    #[cfg(test)]
    note_instance_compile();
    let InstanceCompilePlan {
        capture_damage,
        output_damage,
        output_bounds,
        checkpoint_dependencies,
        output_clip_fallback,
        precomputed_backdrop,
        shared_blur,
    } = plan;
    let visual_group = instance.visual_group;
    let mut outputs = [None; MAX_EFFECT_PROGRAM_NODES];
    let mut uses_precomputed_backdrop = false;

    for (slot, step) in program.lowering.steps.iter().enumerate() {
        #[cfg(test)]
        note_node_visit();
        let node = program.program.nodes.get(step.node_index).ok_or(
            RenderGraphCompileError::InvalidGraph(EffectValidationError::MissingOutputNode),
        )?;
        match &node.kind {
            EffectNodeKind::Source(source) => {
                if let EffectSource::StaticTexture(id) = source {
                    return Err(RenderGraphCompileError::UnsupportedStaticTexture(*id));
                }
                let texture_source = match source {
                    EffectSource::Backdrop if precomputed_backdrop => {
                        GraphTextureSource::PrecomputedBackdrop
                    }
                    EffectSource::Backdrop => GraphTextureSource::CapturedScene,
                    EffectSource::TargetContent => GraphTextureSource::CapturedTarget,
                    EffectSource::StaticTexture(id) => GraphTextureSource::Static(*id),
                };
                let (domain, width, height, working_space) = match source {
                    EffectSource::Backdrop if precomputed_backdrop => (
                        output_bounds,
                        scaled_dimension(
                            output_bounds.width,
                            shared_blur.map_or(1.0, |blur| blur.scale),
                        ),
                        scaled_dimension(
                            output_bounds.height,
                            shared_blur.map_or(1.0, |blur| blur.scale),
                        ),
                        EffectWorkingSpace::LinearSrgb,
                    ),
                    EffectSource::Backdrop => {
                        let domain = crate::effects::damage::align_domain_to_output_lattice(
                            capture_damage.bounding_rect().unwrap_or(output_bounds),
                            program.aggregate_footprint.grid_alignment,
                            output_bounds,
                        );
                        (
                            domain,
                            domain.width,
                            domain.height,
                            EffectWorkingSpace::OutputEncodedSrgb,
                        )
                    }
                    EffectSource::TargetContent => (
                        instance.target_bounds,
                        instance.target_bounds.width,
                        instance.target_bounds.height,
                        EffectWorkingSpace::OutputEncodedSrgb,
                    ),
                    EffectSource::StaticTexture(_) => unreachable!("static textures are rejected"),
                };
                let texture = builder.add_texture_with_layout(
                    texture_source,
                    domain,
                    width,
                    height,
                    working_space,
                )?;
                if !precomputed_backdrop && !matches!(source, EffectSource::StaticTexture(_)) {
                    let kind = match source {
                        EffectSource::Backdrop => RenderPassKind::SceneCapture,
                        EffectSource::TargetContent => RenderPassKind::SurfaceCapture,
                        EffectSource::StaticTexture(_) => unreachable!(),
                    };
                    builder.add_pass(
                        kind,
                        Vec::new(),
                        Some(texture),
                        capture_damage.clone(),
                        instance.id,
                        instance.anchor,
                        None,
                        instance.anchor_scope,
                    )?;
                    let capture_pass = builder
                        .passes
                        .last_mut()
                        .expect("capture pass was appended");
                    if matches!(source, EffectSource::Backdrop) {
                        capture_pass.checkpoint_dependencies = checkpoint_dependencies.to_vec();
                    }
                    capture_pass.visual_group = visual_group;
                }
                store_output(&mut outputs, slot, texture)?;
            }
            EffectNodeKind::DualKawaseBlur(spec) => {
                let input_slot = step.input_slots.first().copied().ok_or(
                    RenderGraphCompileError::InvalidGraph(EffectValidationError::MissingInputNode(
                        node.id,
                    )),
                )?;
                let input = resolve_output(&outputs, input_slot, node.id)?;
                if precomputed_backdrop {
                    uses_precomputed_backdrop = true;
                    store_output(&mut outputs, slot, input)?;
                    continue;
                }
                let input_plan = builder.texture(input);
                let processing_width = scaled_dimension(input_plan.width, spec.scale);
                let processing_height = scaled_dimension(input_plan.height, spec.scale);
                let mut current = input;
                for level in 1..=spec.passes {
                    let divisor = 1_u32 << level.min(31);
                    let width = ceil_div(processing_width, divisor);
                    let height = ceil_div(processing_height, divisor);
                    let texture = builder.add_texture_with_layout(
                        GraphTextureSource::Intermediate,
                        input_plan.domain,
                        width,
                        height,
                        EffectWorkingSpace::LinearSrgb,
                    )?;
                    builder.add_pass(
                        RenderPassKind::DualKawaseDownsample,
                        vec![current],
                        Some(texture),
                        capture_damage.clone(),
                        instance.id,
                        instance.anchor,
                        Some(spec.radius),
                        instance.anchor_scope,
                    )?;
                    current = texture;
                }
                for level in (0..spec.passes).rev() {
                    let divisor = 1_u32 << level.min(31);
                    let width = ceil_div(processing_width, divisor);
                    let height = ceil_div(processing_height, divisor);
                    let texture = builder.add_texture_with_layout(
                        GraphTextureSource::Intermediate,
                        input_plan.domain,
                        width,
                        height,
                        EffectWorkingSpace::LinearSrgb,
                    )?;
                    builder.add_pass(
                        RenderPassKind::DualKawaseUpsample,
                        vec![current],
                        Some(texture),
                        output_damage.clone(),
                        instance.id,
                        instance.anchor,
                        Some(spec.radius),
                        instance.anchor_scope,
                    )?;
                    if level == 0 {
                        builder
                            .passes
                            .last_mut()
                            .expect("final Kawase upsample pass was appended")
                            .final_kawase_upsample = true;
                    }
                    current = texture;
                }
                store_output(&mut outputs, slot, current)?;
            }
            EffectNodeKind::GaussianBlur(spec) => {
                let input_slot = step.input_slots.first().copied().ok_or(
                    RenderGraphCompileError::InvalidGraph(EffectValidationError::MissingInputNode(
                        node.id,
                    )),
                )?;
                let input = resolve_output(&outputs, input_slot, node.id)?;
                let input_plan = builder.texture(input);
                let (full_width, full_height) = (input_plan.width, input_plan.height);
                let levels = spec.reduction_levels();
                let reduced_sigma = spec.reduced_sigma();
                // Each 2x2 reduction and the horizontal kernel run over the
                // capture damage: the vertical kernel then reads rows the
                // horizontal one produced beyond the final damage.
                let mut current = input;
                for level in 1..=levels {
                    let divisor = 1_u32 << level.min(31);
                    let texture = builder.add_texture_with_layout(
                        GraphTextureSource::Intermediate,
                        input_plan.domain,
                        ceil_div(full_width, divisor),
                        ceil_div(full_height, divisor),
                        EffectWorkingSpace::LinearSrgb,
                    )?;
                    builder.add_pass(
                        RenderPassKind::GaussianDownsample,
                        vec![current],
                        Some(texture),
                        capture_damage.clone(),
                        instance.id,
                        instance.anchor,
                        None,
                        instance.anchor_scope,
                    )?;
                    current = texture;
                }
                let reduced_divisor = 1_u32 << levels.min(31);
                let horizontal = builder.add_texture_with_layout(
                    GraphTextureSource::Intermediate,
                    input_plan.domain,
                    ceil_div(full_width, reduced_divisor),
                    ceil_div(full_height, reduced_divisor),
                    EffectWorkingSpace::LinearSrgb,
                )?;
                builder.add_pass(
                    RenderPassKind::GaussianHorizontal,
                    vec![current],
                    Some(horizontal),
                    capture_damage.clone(),
                    instance.id,
                    instance.anchor,
                    Some(reduced_sigma),
                    instance.anchor_scope,
                )?;
                // The vertical kernel writes the full-size result, sampling the
                // reduced texture bilinearly, so no separate upsample pass runs.
                let vertical = builder.add_texture_with_layout(
                    GraphTextureSource::Intermediate,
                    input_plan.domain,
                    full_width,
                    full_height,
                    EffectWorkingSpace::LinearSrgb,
                )?;
                builder.add_pass(
                    RenderPassKind::GaussianVertical,
                    vec![horizontal],
                    Some(vertical),
                    output_damage.clone(),
                    instance.id,
                    instance.anchor,
                    Some(reduced_sigma),
                    instance.anchor_scope,
                )?;
                store_output(&mut outputs, slot, vertical)?;
            }
            EffectNodeKind::ColorMatrix(_)
            | EffectNodeKind::Tint(_)
            | EffectNodeKind::Noise(_)
            | EffectNodeKind::CustomFragment(_)
            | EffectNodeKind::Blend(_)
            | EffectNodeKind::Mask(_) => {
                let mut inputs = step
                    .input_slots
                    .iter()
                    .copied()
                    .map(|input_slot| resolve_output(&outputs, input_slot, node.id))
                    .collect::<Result<Vec<_>, _>>()?;
                let primary_input =
                    inputs
                        .first()
                        .copied()
                        .ok_or(RenderGraphCompileError::InvalidGraph(
                            EffectValidationError::MissingInputNode(node.id),
                        ))?;
                // Stage shaders sample their input over the output's domain, so
                // the full-output shared backdrop is first cropped to the region
                // this window repairs.
                if uses_precomputed_backdrop {
                    let crop_domain = capture_damage.bounding_rect().unwrap_or(output_bounds);
                    let input_plan = builder.texture(primary_input);
                    if input_plan.domain != crop_domain {
                        let cropped = builder.add_texture_with_layout(
                            GraphTextureSource::Intermediate,
                            crop_domain,
                            crop_domain.width,
                            crop_domain.height,
                            input_plan.working_space,
                        )?;
                        builder.add_pass(
                            RenderPassKind::NormalizeInput,
                            vec![primary_input],
                            Some(cropped),
                            output_damage.expand_clamped_xy(
                                step.stage_footprint.sample_radius_x,
                                step.stage_footprint.sample_radius_y,
                                crop_domain,
                            ),
                            instance.id,
                            instance.anchor,
                            None,
                            instance.anchor_scope,
                        )?;
                        builder
                            .passes
                            .last_mut()
                            .expect("backdrop crop pass was appended")
                            .visual_group = visual_group;
                        inputs[0] = cropped;
                    }
                }
                let primary_input = inputs[0];
                let primary_plan = builder.texture(primary_input);
                let multi_input = inputs.len() > 1;
                let mut normalized_inputs = Vec::with_capacity(inputs.len());
                for input in inputs {
                    let input_plan = builder.texture(input);
                    let needs_normalization = multi_input
                        && (input_plan.domain != primary_plan.domain
                            || input_plan.width != primary_plan.width
                            || input_plan.height != primary_plan.height
                            || input_plan.working_space != program.program.working_space
                            || input_plan.origin != primary_plan.origin);
                    if !needs_normalization {
                        normalized_inputs.push(input);
                        continue;
                    }
                    let normalized = builder.add_texture_with_layout(
                        GraphTextureSource::Intermediate,
                        primary_plan.domain,
                        primary_plan.width,
                        primary_plan.height,
                        program.program.working_space,
                    )?;
                    let normalized_damage = output_damage.expand_clamped_xy(
                        step.stage_footprint.sample_radius_x,
                        step.stage_footprint.sample_radius_y,
                        primary_plan.domain,
                    );
                    builder.add_pass(
                        RenderPassKind::NormalizeInput,
                        vec![input],
                        Some(normalized),
                        normalized_damage,
                        instance.id,
                        instance.anchor,
                        None,
                        instance.anchor_scope,
                    )?;
                    let normalize_pass = builder
                        .passes
                        .last_mut()
                        .expect("input normalization pass was appended");
                    normalize_pass.color_conversion =
                        color_conversion(input_plan.working_space, program.program.working_space);
                    normalize_pass.visual_group = visual_group;
                    normalized_inputs.push(normalized);
                }
                let inputs = normalized_inputs;
                let primary_input =
                    inputs
                        .first()
                        .copied()
                        .ok_or(RenderGraphCompileError::InvalidGraph(
                            EffectValidationError::MissingInputNode(node.id),
                        ))?;
                let input_plan = builder.texture(primary_input);
                let output_domain = if uses_precomputed_backdrop {
                    capture_damage.bounding_rect().unwrap_or(output_bounds)
                } else {
                    input_plan.domain
                };
                let output_width = if uses_precomputed_backdrop {
                    output_domain.width
                } else {
                    input_plan.width
                };
                let output_height = if uses_precomputed_backdrop {
                    output_domain.height
                } else {
                    input_plan.height
                };
                let output = builder.add_texture_with_layout(
                    GraphTextureSource::Intermediate,
                    output_domain,
                    output_width,
                    output_height,
                    program.program.working_space,
                )?;
                let kind = match node.kind {
                    EffectNodeKind::Blend(_) => RenderPassKind::Blend,
                    EffectNodeKind::Mask(_) => RenderPassKind::Mask,
                    _ => RenderPassKind::Fragment,
                };
                builder.add_stage_pass(
                    kind,
                    inputs,
                    Some(output),
                    output_damage.clone(),
                    instance.id,
                    instance.anchor,
                    node.kind.clone(),
                    instance.anchor_scope,
                )?;
                builder
                    .passes
                    .last_mut()
                    .expect("stage pass was appended")
                    .parameter_block = instance.parameter_block.clone();
                builder
                    .passes
                    .last_mut()
                    .expect("stage pass was appended")
                    .color_conversion = if multi_input {
                    EffectColorConversion::None
                } else {
                    color_conversion(input_plan.working_space, program.program.working_space)
                };
                builder
                    .passes
                    .last_mut()
                    .expect("stage pass was appended")
                    .visual_group = visual_group;
                store_output(&mut outputs, slot, output)?;
            }
        }
    }

    let final_texture = outputs
        .get(program.lowering.output_slot)
        .copied()
        .flatten()
        .ok_or(RenderGraphCompileError::InvalidGraph(
            EffectValidationError::MissingOutputNode,
        ))?;
    let kind = match instance.anchor {
        EffectAnchor::OutputPostProcess => RenderPassKind::OutputPostProcess,
        EffectAnchor::BeforeSurface(_)
        | EffectAnchor::ReplaceSurface(_)
        | EffectAnchor::AfterSurface(_) => RenderPassKind::Composite,
    };
    let composite = builder.add_pass(
        kind,
        vec![final_texture],
        Some(output_texture),
        output_damage.clone(),
        instance.id,
        instance.anchor,
        None,
        instance.anchor_scope,
    )?;
    let final_working_space = builder.texture(final_texture).working_space;
    let encode_output = final_working_space == EffectWorkingSpace::LinearSrgb;
    let final_pass = builder
        .passes
        .last_mut()
        .expect("final composite pass was appended");
    final_pass.alpha_mode = program.program.alpha_mode;
    final_pass.coverage = matches!(
        kind,
        RenderPassKind::Composite | RenderPassKind::OutputPostProcess
    )
    .then(|| instance.coverage.clone())
    .flatten()
    .filter(EffectCoverage::is_enabled);
    final_pass.color_conversion =
        color_conversion(final_working_space, EffectWorkingSpace::OutputEncodedSrgb);
    final_pass.encode_output =
        encode_output || final_pass.color_conversion == EffectColorConversion::EncodeLinearToSrgb;
    final_pass.visual_group = visual_group;
    final_pass.composite_opacity = instance.composite_opacity;
    final_pass.visible_clip_fallback =
        output_clip_fallback.map(|fallback| (fallback.input_rect_count, fallback.clip_rect_count));
    Ok(composite)
}

fn color_conversion(
    input: EffectWorkingSpace,
    output: EffectWorkingSpace,
) -> EffectColorConversion {
    match (input, output) {
        (EffectWorkingSpace::OutputEncodedSrgb, EffectWorkingSpace::LinearSrgb) => {
            EffectColorConversion::DecodeSrgbToLinear
        }
        (EffectWorkingSpace::LinearSrgb, EffectWorkingSpace::OutputEncodedSrgb) => {
            EffectColorConversion::EncodeLinearToSrgb
        }
        _ => EffectColorConversion::None,
    }
}

pub(super) fn scaled_dimension(value: u32, scale: f32) -> u32 {
    (f64::from(value) * f64::from(scale)).ceil().max(1.0) as u32
}

pub(super) fn ceil_div(value: u32, divisor: u32) -> u32 {
    value.saturating_add(divisor.saturating_sub(1)) / divisor.max(1)
}
