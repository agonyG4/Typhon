use super::*;

pub(super) fn build_pass_position_map(passes: &[CompiledRenderPass]) -> Vec<Option<usize>> {
    let max_pass_id = passes
        .iter()
        .map(|pass| usize::from(pass.id.get()))
        .max()
        .unwrap_or(0);
    let mut position_by_id = vec![None; max_pass_id.saturating_add(1)];
    for (position, pass) in passes.iter().enumerate() {
        let id = usize::from(pass.id.get());
        debug_assert!(
            id <= MAX_GRAPH_PASSES,
            "compiled pass ID must fit the graph pass bound"
        );
        #[cfg(test)]
        note_peak_live_pass_position_map_entry();
        if let Some(mapped_position) = position_by_id.get_mut(id) {
            debug_assert!(
                mapped_position.is_none(),
                "compiled pass IDs must be unique for peak-live mapping"
            );
            *mapped_position = Some(position);
        }
    }
    position_by_id
}

pub(super) fn peak_live_intermediates(
    passes: &[CompiledRenderPass],
    textures: &[GraphTexturePlan],
) -> usize {
    if passes.is_empty() {
        return 0;
    }

    let position_by_id = build_pass_position_map(passes);

    let mut delta = vec![0_i32; passes.len() + 1];
    for texture in textures
        .iter()
        .filter(|texture| texture.source == GraphTextureSource::Intermediate)
    {
        let (first, last) = match (texture.first_use, texture.last_use) {
            (None, None) => continue,
            (None, Some(_)) | (Some(_), None) => {
                debug_assert!(false, "intermediate texture must have a complete lifetime");
                continue;
            }
            (Some(first), Some(last)) => (first, last),
        };
        let interval = match (
            position_by_id
                .get(usize::from(first.get()))
                .copied()
                .flatten(),
            position_by_id
                .get(usize::from(last.get()))
                .copied()
                .flatten(),
        ) {
            (Some(first), Some(last)) if first <= last => (first, last),
            (Some(first), Some(last)) => {
                debug_assert!(first <= last);
                continue;
            }
            _ => {
                debug_assert!(
                    false,
                    "intermediate texture lifetime references a removed pass"
                );
                (0, passes.len() - 1)
            }
        };
        #[cfg(test)]
        note_peak_live_interval_insertion();
        delta[interval.0] += 1;
        delta[interval.1 + 1] -= 1;
    }

    let mut live = 0_i32;
    let mut peak = 0_i32;
    for change in delta.into_iter().take(passes.len()) {
        #[cfg(test)]
        note_peak_live_sweep_step();
        live += change;
        peak = peak.max(live);
    }
    usize::try_from(peak).unwrap_or(0)
}

pub(super) fn fuse_compatible_local_stages(builder: &mut GraphBuilder) {
    let mut index = 0;
    while index + 1 < builder.passes.len() {
        let (first, second) = (&builder.passes[index], &builder.passes[index + 1]);
        let Some(first_stage) = first.stage.as_ref() else {
            index += 1;
            continue;
        };
        let Some(first_output) = first.output else {
            index += 1;
            continue;
        };
        let Some(second_stage) = builder.passes[index + 1].stage.as_ref() else {
            index += 1;
            continue;
        };
        let can_fuse = first.kind == RenderPassKind::Fragment
            && second.kind == RenderPassKind::Fragment
            && first.instance == second.instance
            && second.inputs.len() == 1
            && second.inputs[0] == first_output
            && first.fused_stages.is_empty()
            && second.fused_stages.is_empty()
            && compatible_local_stage_order(first_stage, second_stage)
            && builder
                .textures
                .iter()
                .find(|texture| texture.id == first_output)
                .is_some_and(|texture| texture.last_use == Some(second.id));
        if !can_fuse {
            index += 1;
            continue;
        }
        let second_stage = second_stage.clone();
        let old_output = first.output.expect("fusion input output exists");
        let new_output = second.output.expect("fusion output exists");
        let second_id = second.id;
        let first_id = first.id;
        builder.passes[index].output = Some(new_output);
        builder.passes[index].damage = builder.passes[index + 1].damage.clone();
        builder.passes[index].fused_stages.push(second_stage);
        builder.passes.remove(index + 1);
        if let Some(texture) = builder
            .textures
            .iter_mut()
            .find(|texture| texture.id == old_output)
        {
            texture.first_use = None;
            texture.last_use = None;
        }
        if let Some(texture) = builder
            .textures
            .iter_mut()
            .find(|texture| texture.id == new_output)
        {
            if texture.first_use == Some(second_id) {
                texture.first_use = Some(first_id);
            }
            if texture.last_use == Some(second_id) {
                texture.last_use = Some(first_id);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct TerminalKawaseFusionStats {
    pub(super) candidates: usize,
    pub(super) fusions: usize,
    pub(super) passes_elided: usize,
}

pub(super) struct TerminalKawaseTailRewrite {
    pub(super) retained_input: GraphTextureId,
    pub(super) composite_index: usize,
    pub(super) metadata: CompiledTerminalKawaseComposite,
    pub(super) parameter_block: crate::effects::EffectParameterBlock,
}

pub(super) fn fuse_terminal_kawase_composites(
    builder: &mut GraphBuilder,
    enabled: bool,
) -> TerminalKawaseFusionStats {
    let mut stats = TerminalKawaseFusionStats::default();
    let mut index = 0;
    while index + 2 < builder.passes.len() {
        let is_terminal_shape = builder.passes[index].kind == RenderPassKind::DualKawaseUpsample
            && builder.passes[index + 1].kind == RenderPassKind::Fragment
            && builder.passes[index + 2].kind == RenderPassKind::Composite;
        if !is_terminal_shape {
            index += 1;
            continue;
        }

        stats.candidates = stats.candidates.saturating_add(1);
        let rewrite = enabled
            .then(|| terminal_kawase_tail_rewrite(builder, index, index + 1, index + 2))
            .flatten();
        let Some(rewrite) = rewrite else {
            index += 1;
            continue;
        };

        let TerminalKawaseTailRewrite {
            retained_input,
            composite_index,
            metadata,
            parameter_block,
        } = rewrite;
        let composite = &mut builder.passes[composite_index];
        composite.inputs[0] = retained_input;
        composite.terminal_kawase = Some(metadata);
        composite.parameter_block = parameter_block;
        builder.passes.remove(index + 1);
        builder.passes.remove(index);
        stats.fusions = stats.fusions.saturating_add(1);
        stats.passes_elided = stats.passes_elided.saturating_add(2);
        index += 1;
    }
    stats
}

pub(super) fn terminal_kawase_tail_rewrite(
    builder: &GraphBuilder,
    upsample_index: usize,
    fragment_index: usize,
    composite_index: usize,
) -> Option<TerminalKawaseTailRewrite> {
    let upsample = builder.passes.get(upsample_index)?;
    let fragment = builder.passes.get(fragment_index)?;
    let composite = builder.passes.get(composite_index)?;
    if upsample.kind != RenderPassKind::DualKawaseUpsample
        || fragment.kind != RenderPassKind::Fragment
        || composite.kind != RenderPassKind::Composite
        || upsample.instance != fragment.instance
        || fragment.instance != composite.instance
        || upsample.anchor != fragment.anchor
        || fragment.anchor != composite.anchor
        || upsample.anchor_scope != fragment.anchor_scope
        || fragment.anchor_scope != composite.anchor_scope
        || upsample.inputs.len() != 1
        || fragment.inputs.len() != 1
        || composite.inputs.len() != 1
        || upsample.stage.is_some()
        || fragment.stage.is_none()
        || composite.stage.is_some()
        || !upsample.fused_stages.is_empty()
        || composite.terminal_kawase.is_some()
        || !pass_has_transferable_intermediate_metadata(upsample)
        || !pass_has_transferable_intermediate_metadata(fragment)
        || fragment.visual_group != composite.visual_group
    {
        return None;
    }

    let upsample_output = upsample.output?;
    let fragment_output = fragment.output?;
    let retained_input = upsample.inputs[0];
    if fragment.inputs[0] != upsample_output || composite.inputs[0] != fragment_output {
        return None;
    }
    let radius = upsample.blur_radius?;
    if !radius.is_finite() || radius.is_sign_negative() {
        return None;
    }

    let upsample_texture = builder
        .textures
        .iter()
        .find(|texture| texture.id == upsample_output)?;
    let fragment_texture = builder
        .textures
        .iter()
        .find(|texture| texture.id == fragment_output)?;
    let retained_texture = builder
        .textures
        .iter()
        .find(|texture| texture.id == retained_input)?;
    let composite_output = composite
        .output
        .and_then(|output| builder.textures.iter().find(|texture| texture.id == output))?;
    if retained_texture.source != GraphTextureSource::Intermediate
        || upsample_texture.source != GraphTextureSource::Intermediate
        || fragment_texture.source != GraphTextureSource::Intermediate
        || composite_output.source != GraphTextureSource::Output
        || retained_texture.domain != upsample_texture.domain
        || upsample_texture.domain != fragment_texture.domain
        || retained_texture.working_space != EffectWorkingSpace::LinearSrgb
        || upsample_texture.working_space != EffectWorkingSpace::LinearSrgb
        || fragment_texture.working_space != EffectWorkingSpace::LinearSrgb
        || upsample.color_conversion != EffectColorConversion::None
        || fragment.color_conversion != EffectColorConversion::None
        || composite.color_conversion != EffectColorConversion::EncodeLinearToSrgb
        || !composite.encode_output
        || fragment_texture.width != fragment_texture.domain.width
        || fragment_texture.height != fragment_texture.domain.height
        || upsample_texture.width != fragment_texture.width
        || upsample_texture.height != fragment_texture.height
        || retained_texture.width != ceil_div(fragment_texture.width, 2)
        || retained_texture.height != ceil_div(fragment_texture.height, 2)
        || retained_texture.origin != upsample_texture.origin
        || upsample_texture.origin != fragment_texture.origin
        || count_texture_consumers(&builder.passes, upsample_output) != 1
        || count_texture_consumers(&builder.passes, fragment_output) != 1
    {
        return None;
    }

    let local_stage = fragment.stage.as_ref()?.clone();
    if !valid_terminal_local_stage_chain(&local_stage, &fragment.fused_stages) {
        return None;
    }
    Some(TerminalKawaseTailRewrite {
        retained_input,
        composite_index,
        metadata: CompiledTerminalKawaseComposite {
            blur_radius: radius,
            local_stage,
            fused_local_stages: fragment.fused_stages.clone(),
            virtual_full_resolution: CompiledTerminalTextureLayout {
                width: fragment_texture.width,
                height: fragment_texture.height,
                domain: fragment_texture.domain,
                working_space: fragment_texture.working_space,
                origin: fragment_texture.origin,
            },
        },
        parameter_block: fragment.parameter_block.clone(),
    })
}

fn pass_has_transferable_intermediate_metadata(pass: &CompiledRenderPass) -> bool {
    pass.coverage.is_none()
        && pass.alpha_mode == EffectAlphaMode::Preserve
        && !pass.encode_output
        && pass.color_conversion == EffectColorConversion::None
        && pass.checkpoint_dependencies.is_empty()
        && pass.visible_clip_fallback.is_none()
        && pass.terminal_kawase.is_none()
}

pub(super) fn valid_terminal_local_stage_chain(
    first: &EffectNodeKind,
    fused: &[EffectNodeKind],
) -> bool {
    fn rank(stage: &EffectNodeKind) -> Option<u8> {
        Some(match stage {
            EffectNodeKind::ColorMatrix(_) => 0,
            EffectNodeKind::Tint(_) => 1,
            EffectNodeKind::Noise(_) => 2,
            _ => return None,
        })
    }
    let Some(mut previous) = rank(first) else {
        return false;
    };
    for stage in fused {
        let Some(current) = rank(stage) else {
            return false;
        };
        if current <= previous {
            return false;
        }
        previous = current;
    }
    true
}

fn count_texture_consumers(passes: &[CompiledRenderPass], texture: GraphTextureId) -> usize {
    passes
        .iter()
        .filter(|pass| pass.inputs.contains(&texture))
        .count()
}

pub(super) fn rebuild_texture_lifetimes(builder: &mut GraphBuilder) {
    for texture in &mut builder.textures {
        texture.first_use = None;
        texture.last_use = None;
    }
    for pass in &builder.passes {
        for texture_id in pass.inputs.iter().copied().chain(pass.output) {
            let Some(texture) = builder
                .textures
                .iter_mut()
                .find(|texture| texture.id == texture_id)
            else {
                debug_assert!(false, "compiled pass must reference a planned texture");
                continue;
            };
            if texture.first_use.is_none() {
                texture.first_use = Some(pass.id);
            }
            texture.last_use = Some(pass.id);
        }
    }
}

fn compatible_local_stage_order(first: &EffectNodeKind, second: &EffectNodeKind) -> bool {
    fn rank(stage: &EffectNodeKind) -> Option<u8> {
        Some(match stage {
            EffectNodeKind::ColorMatrix(_) => 0,
            EffectNodeKind::Tint(_) => 1,
            EffectNodeKind::Noise(_) => 2,
            _ => return None,
        })
    }
    rank(first)
        .zip(rank(second))
        .is_some_and(|(first, second)| second > first)
}
