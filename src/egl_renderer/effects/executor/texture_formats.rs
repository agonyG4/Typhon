//! Exact channel-redundancy analysis for transient intermediate storage.
//! No precision reduction: a scalar FP16 value is sampled as (r,r,r,r).
use super::*;
use oblivion_one::effects::EffectWorkingSpace;
use rustc_hash::FxHashSet;

const MAX_ANALYSIS_ITEMS: usize = 8192;

pub(in crate::egl_renderer) fn equal_matrix_channels(
    spec: &oblivion_one::effects::ColorMatrixSpec,
) -> bool {
    // GL matrix uniforms are column-major. Every output row must be
    // bit-identical; all inputs and coefficients remain independent.
    spec.matrix
        .chunks_exact(4)
        .chain(std::iter::once(spec.bias.as_slice()))
        .all(|c| c[0].is_finite() && c.iter().all(|v| v.to_bits() == c[0].to_bits()))
}

fn ordinary(pass: &CompiledRenderPass) -> bool {
    pass.fused_stages.is_empty()
        && pass.terminal_kawase.is_none()
        && pass.checkpoint_dependencies.is_empty()
}

fn shader_consumer(pass: &CompiledRenderPass) -> bool {
    ordinary(pass)
        && matches!(
            pass.kind,
            RenderPassKind::DualKawaseDownsample
                | RenderPassKind::DualKawaseUpsample
                | RenderPassKind::Composite
                | RenderPassKind::OutputPostProcess
        )
        && pass.inputs.len() == 1
}

pub(super) fn compact_texture_formats(
    graph: &CompiledFrameGraph,
    selected: &[GraphPassId],
    bound: &HashMap<GraphTextureId, GraphTextureBinding>,
    retained: Option<&super::retained::RetainedOutputPlan>,
) -> FxHashSet<GraphTextureId> {
    let mut formats = FxHashSet::default();
    if graph.passes.len().saturating_add(graph.textures.len()) > MAX_ANALYSIS_ITEMS
        || graph
            .passes
            .iter()
            .any(|p| !p.checkpoint_dependencies.is_empty())
        || graph
            .textures
            .iter()
            .any(|t| t.source == GraphTextureSource::PrecomputedBackdrop)
    {
        return formats;
    }
    // Common colored blur has no scalar-producing matrix. Avoid building
    // any indexes for those graphs, even with the experimental flag enabled.
    if !graph.passes.iter().any(|pass| {
        matches!(&pass.stage,
        Some(EffectNodeKind::ColorMatrix(spec)) if equal_matrix_channels(spec))
    }) {
        return formats;
    }
    let mut selected_ids = FxHashSet::default();
    selected_ids.extend(selected.iter().copied());
    let mut producer = HashMap::default();
    let mut rejected = FxHashSet::default();
    let mut used = FxHashSet::default();
    let mut items = graph.passes.len() + graph.textures.len();
    for pass in &graph.passes {
        if let Some(out) = pass.output {
            let Ok(plan) = graph_texture(graph, out) else {
                return FxHashSet::default();
            };
            // Output framebuffer may be written by multiple composites;
            // only intermediate storage requires a unique producer.
            if plan.source != GraphTextureSource::Output && producer.insert(out, pass.id).is_some()
            {
                return FxHashSet::default();
            }
        }
        items = items.saturating_add(pass.inputs.len());
        if items > MAX_ANALYSIS_ITEMS {
            return FxHashSet::default();
        }
        for &id in &pass.inputs {
            used.insert(id);
            if !shader_consumer(pass) {
                rejected.insert(id);
            }
        }
    }
    // Semantic equality can propagate through a stage even when its input
    // stays RGBA16F, so track it independently of the storage decision.
    let mut scalar = FxHashSet::default();
    for pass in &graph.passes {
        let Some(out) = pass.output else {
            continue;
        };
        if !ordinary(pass)
            || !selected_ids.contains(&pass.id)
            || pass.inputs.len() != 1
            || pass.color_conversion == EffectColorConversion::EncodeLinearToSrgb
        {
            continue;
        }
        let Ok(dst) = graph_texture(graph, out) else {
            continue;
        };
        if dst.source != GraphTextureSource::Intermediate
            || dst.first_use != Some(pass.id)
            || dst.working_space != EffectWorkingSpace::LinearSrgb
            || bound.contains_key(&out)
            || retained.is_some_and(|r| r.is_candidate_texture(out))
        {
            continue;
        }
        let equal = match (&pass.kind, &pass.stage) {
            (RenderPassKind::Fragment, Some(EffectNodeKind::ColorMatrix(spec))) => {
                equal_matrix_channels(spec)
            }
            (RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample, None) => {
                scalar.contains(&pass.inputs[0])
                    && pass.color_conversion == EffectColorConversion::None
                    && pass.blur_radius.is_some_and(|r| r.is_finite() && r >= 0.)
                    && graph_texture(graph, pass.inputs[0])
                        .is_ok_and(|t| t.working_space == EffectWorkingSpace::LinearSrgb)
            }
            _ => false,
        };
        if !equal {
            continue;
        }
        scalar.insert(out);
        if used.contains(&out) && !rejected.contains(&out) {
            formats.insert(out);
        }
    }
    formats
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::effects::ColorMatrixSpec;
    #[test]
    fn adaptive_texture_format_requires_identical_finite_matrix_rows() {
        let mut spec = ColorMatrixSpec {
            matrix: [0.25; 16],
            bias: [0.125; 4],
        };
        assert!(equal_matrix_channels(&spec));
        spec.matrix[7] = 0.5;
        assert!(!equal_matrix_channels(&spec));
        spec.matrix[7] = 0.25;
        spec.bias[2] = 0.0;
        assert!(!equal_matrix_channels(&spec));
        spec.bias = [f32::NAN; 4];
        assert!(!equal_matrix_channels(&spec));
        assert!(!equal_matrix_channels(&ColorMatrixSpec::IDENTITY));
    }
}
