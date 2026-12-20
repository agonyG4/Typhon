use super::*;

fn pass_input_sampling_radius(pass: &CompiledRenderPass) -> Option<(f64, f64, bool, bool)> {
    match pass.kind {
        RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample => {
            let radius = pass.blur_radius?;
            if !radius.is_finite() || radius.is_sign_negative() {
                return None;
            }
            Some((f64::from(radius), f64::from(radius), false, true))
        }
        // A 2x2 reduction reads only its own four texels.
        RenderPassKind::GaussianDownsample => Some((0.0, 0.0, false, true)),
        RenderPassKind::GaussianHorizontal | RenderPassKind::GaussianVertical => {
            let sigma = pass.blur_radius?;
            if !sigma.is_finite() || sigma <= 0.0 {
                return None;
            }
            let support = f64::from(crate::effects::gaussian_kernel_support_texels(sigma));
            if pass.kind == RenderPassKind::GaussianHorizontal {
                Some((support, 0.0, false, true))
            } else {
                Some((0.0, support, false, true))
            }
        }
        RenderPassKind::NormalizeInput => Some((0.0, 0.0, true, true)),
        RenderPassKind::Composite => Some((0.0, 0.0, true, true)),
        RenderPassKind::OutputPostProcess => Some((0.0, 0.0, true, true)),
        RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture => {
            Some((0.0, 0.0, false, false))
        }
        RenderPassKind::Fragment | RenderPassKind::Blend | RenderPassKind::Mask => {
            let (radius_x, radius_y) = match pass.stage.as_ref() {
                Some(EffectNodeKind::CustomFragment(spec)) => (
                    spec.declared_footprint.sample_radius_x,
                    spec.declared_footprint.sample_radius_y,
                ),
                _ => (0, 0),
            };
            Some((f64::from(radius_x), f64::from(radius_y), false, false))
        }
    }
}

pub(super) fn physical_coverage_to_logical_rect(
    coverage: GraphTexturePhysicalRect,
    texture: &GraphTexturePlan,
) -> Option<EffectRect> {
    if coverage.width() == 0
        || coverage.height() == 0
        || texture.width == 0
        || texture.height == 0
        || texture.domain.width == 0
        || texture.domain.height == 0
    {
        return None;
    }
    let left = scale_texture_edge(
        coverage.left.min(texture.width),
        texture.domain.width,
        texture.width,
        false,
    );
    let top = scale_texture_edge(
        coverage.top.min(texture.height),
        texture.domain.height,
        texture.height,
        false,
    );
    let right = scale_texture_edge(
        coverage.right.min(texture.width),
        texture.domain.width,
        texture.width,
        true,
    );
    let bottom = scale_texture_edge(
        coverage.bottom.min(texture.height),
        texture.domain.height,
        texture.height,
        true,
    );
    let x = i64::from(texture.domain.x) + i64::from(left);
    let y = i64::from(texture.domain.y) + i64::from(top);
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    EffectRect::new(
        i32::try_from(x).ok()?,
        i32::try_from(y).ok()?,
        width,
        height,
    )
}

#[derive(Clone, Copy)]
struct TextureAxisMapping {
    output_size: u32,
    output_domain_origin: i32,
    output_domain_size: u32,
    input_size: u32,
    input_domain_origin: i32,
    input_domain_size: u32,
}

fn output_center_to_input_texel(
    output_center: f64,
    mapping: TextureAxisMapping,
    logical_mapping: bool,
) -> f64 {
    if logical_mapping {
        let logical_position = f64::from(mapping.output_domain_origin)
            + output_center * f64::from(mapping.output_domain_size)
                / f64::from(mapping.output_size);
        (logical_position - f64::from(mapping.input_domain_origin)) * f64::from(mapping.input_size)
            / f64::from(mapping.input_domain_size)
            - 0.5
    } else {
        output_center * f64::from(mapping.input_size) / f64::from(mapping.output_size) - 0.5
    }
}

fn sampled_input_axis_bounds(
    output_start: u32,
    output_end: u32,
    mapping: TextureAxisMapping,
    radius: f64,
    logical_mapping: bool,
    linear_filter_support: bool,
) -> Option<(u32, u32)> {
    if output_start >= output_end || mapping.output_size == 0 || mapping.input_size == 0 {
        return None;
    }
    let first_sample =
        output_center_to_input_texel(f64::from(output_start) + 0.5, mapping, logical_mapping)
            - radius;
    let last_sample = output_center_to_input_texel(
        f64::from(output_end.saturating_sub(1)) + 0.5,
        mapping,
        logical_mapping,
    ) + radius;
    if !first_sample.is_finite() || !last_sample.is_finite() {
        return None;
    }
    if last_sample < 0.0 {
        return Some((0, 1));
    }
    if first_sample >= f64::from(mapping.input_size) {
        return Some((mapping.input_size - 1, mapping.input_size));
    }
    let left = first_sample
        .floor()
        .clamp(0.0, f64::from(mapping.input_size)) as u32;
    let right_unclipped = if linear_filter_support {
        last_sample.floor() + 2.0
    } else {
        last_sample.ceil() + 1.0
    };
    let right = right_unclipped.clamp(0.0, f64::from(mapping.input_size)) as u32;
    (right > left).then_some((left, right))
}

fn map_region_to_input_texture(
    demanded_output: &EffectRegion,
    output: &GraphTexturePlan,
    input: &GraphTexturePlan,
    radius_x: f64,
    radius_y: f64,
    logical_mapping: bool,
    linear_filter_support: bool,
) -> Option<EffectRegion> {
    if output.width == 0
        || output.height == 0
        || input.width == 0
        || input.height == 0
        || output.domain.width == 0
        || output.domain.height == 0
        || input.domain.width == 0
        || input.domain.height == 0
        || demanded_output.bounding_rect().is_none()
    {
        return None;
    }

    let mut result = EffectRegion::empty();
    let mut bounds: Option<EffectRect> = None;
    for requested in demanded_output.rects() {
        let Some(output_coverage) = logical_rect_to_physical_coverage(*requested, output) else {
            continue;
        };
        let (left, right) = sampled_input_axis_bounds(
            output_coverage.left,
            output_coverage.right,
            TextureAxisMapping {
                output_size: output.width,
                output_domain_origin: output.domain.x,
                output_domain_size: output.domain.width,
                input_size: input.width,
                input_domain_origin: input.domain.x,
                input_domain_size: input.domain.width,
            },
            radius_x,
            logical_mapping,
            linear_filter_support,
        )?;
        let (top, bottom) = sampled_input_axis_bounds(
            output_coverage.top,
            output_coverage.bottom,
            TextureAxisMapping {
                output_size: output.height,
                output_domain_origin: output.domain.y,
                output_domain_size: output.domain.height,
                input_size: input.height,
                input_domain_origin: input.domain.y,
                input_domain_size: input.domain.height,
            },
            radius_y,
            logical_mapping,
            linear_filter_support,
        )?;
        let required = GraphTexturePhysicalRect {
            left,
            top,
            right,
            bottom,
        };
        let mapped = physical_coverage_to_logical_rect(required, input)?;
        // Same overflow check as recomputing the whole bounding rect after
        // every push, without the quadratic rescan.
        bounds = Some(match bounds {
            Some(bounds) => bounds.union(mapped)?,
            None => mapped,
        });
        result.push_covering(mapped);
    }
    Some(result)
}

/// Returns the current logical input region needed to rasterize a pass output
/// region. The result is expressed in the input texture's logical domain and
/// includes the implemented shader sampling footprint and linear-filter
/// support. Executors use this same calculation when checking producer
/// validity before a pass samples an input.
pub fn required_input_region(
    pass: &CompiledRenderPass,
    demanded_output: &EffectRegion,
    output: &GraphTexturePlan,
    input: &GraphTexturePlan,
) -> Option<EffectRegion> {
    if let Some(terminal) = pass.terminal_kawase.as_ref() {
        return required_terminal_kawase_input_region(
            pass,
            demanded_output,
            output,
            input,
            terminal,
        );
    }
    let (mut radius_x, mut radius_y, logical_mapping, linear_filter_support) =
        pass_input_sampling_radius(pass)?;
    if let Some(EffectNodeKind::CustomFragment(_)) = pass.stage.as_ref() {
        radius_x *= f64::from(input.width) / f64::from(input.domain.width.max(1));
        radius_y *= f64::from(input.height) / f64::from(input.domain.height.max(1));
    }
    map_region_to_input_texture(
        demanded_output,
        output,
        input,
        radius_x,
        radius_y,
        logical_mapping,
        linear_filter_support,
    )
}

fn required_terminal_kawase_input_region(
    pass: &CompiledRenderPass,
    demanded_output: &EffectRegion,
    output: &GraphTexturePlan,
    input: &GraphTexturePlan,
    terminal: &CompiledTerminalKawaseComposite,
) -> Option<EffectRegion> {
    if pass.kind != RenderPassKind::Composite
        || pass.inputs.as_slice() != [input.id]
        || pass.output != Some(output.id)
        || output.source != GraphTextureSource::Output
        || !terminal.blur_radius.is_finite()
        || terminal.blur_radius.is_sign_negative()
        || terminal.virtual_full_resolution.width == 0
        || terminal.virtual_full_resolution.height == 0
        || terminal.virtual_full_resolution.width != terminal.virtual_full_resolution.domain.width
        || terminal.virtual_full_resolution.height != terminal.virtual_full_resolution.domain.height
        || terminal.virtual_full_resolution.domain != input.domain
        || input.width != ceil_div(terminal.virtual_full_resolution.width, 2)
        || input.height != ceil_div(terminal.virtual_full_resolution.height, 2)
        || terminal.virtual_full_resolution.working_space != EffectWorkingSpace::LinearSrgb
        || terminal.virtual_full_resolution.working_space != input.working_space
        || terminal.virtual_full_resolution.origin != input.origin
    {
        return None;
    }

    // Recreate the three removed logical mappings exactly: the old Composite
    // sampled the Fragment output, the Fragment sampled the final Upsample
    // output, and that Upsample sampled the retained half-resolution texture.
    let virtual_layout = terminal.virtual_full_resolution;
    let virtual_upsample_output = GraphTexturePlan {
        id: input.id,
        source: GraphTextureSource::Intermediate,
        width: virtual_layout.width,
        height: virtual_layout.height,
        domain: virtual_layout.domain,
        working_space: virtual_layout.working_space,
        origin: virtual_layout.origin,
        first_use: None,
        last_use: None,
    };
    let virtual_fragment_output = virtual_upsample_output.clone();
    let composite_input = map_region_to_input_texture(
        demanded_output,
        output,
        &virtual_fragment_output,
        0.0,
        0.0,
        true,
        true,
    )?;
    let fragment_input = map_region_to_input_texture(
        &composite_input,
        &virtual_fragment_output,
        &virtual_upsample_output,
        0.0,
        0.0,
        false,
        false,
    )?;
    let radius = f64::from(terminal.blur_radius);
    map_region_to_input_texture(
        &fragment_input,
        &virtual_upsample_output,
        input,
        radius,
        radius,
        false,
        true,
    )
}
