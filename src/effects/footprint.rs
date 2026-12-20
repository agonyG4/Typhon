use super::{
    DualKawaseBlurSpec, EffectFootprint, EffectNodeKind, EffectValidationError, GaussianBlurSpec,
};

/// Returns an aggregate source-space bound for the compiled Dual Kawase chain.
///
/// For `P` levels, the input texel scales of the downsample passes are bounded
/// by `1, 2/s, ..., 2^(P-1)/s`; the upsample passes use
/// `2/s, 4/s, ..., 2^P/s`. Both sums are at most
/// `3 * (2^P - 1) / s`. `scaled_dimension()` followed by `ceil_div()` can only
/// make a level texture larger than its ideal fractional size, so this also
/// bounds every odd and tiny domain.
///
/// Each Kawase sample moves by `radius` input texels. Reverse demand also
/// covers the sampler's linear-filtered texel cells: `sampled_input_axis_bounds()`
/// can reach two input texels beyond that offset, and converting the covered
/// physical input cells back to logical bounds adds at most one more input
/// texel. Converting a demanded logical output interval to physical coverage
/// adds one output texel. For every downsample after the first, that output
/// texel is at most two input texels; for an upsample it is at most one. The
/// first downsample is exceptional: its output texel can span `2/s` source
/// pixels, so account for that separately. Thus offset, linear-filter, input
/// conversion, and output-coverage support are bounded by
/// `(radius + 5) * 3 * (2^P - 1) / s + 2/s`.
///
/// The final logical Composite can add one output pixel and three final-input
/// texels (`3/s`); another output pixel covers conversion between sampled
/// pixel cells and the planner's integer damage rectangle. Captures start at
/// 1:1 source texel per logical pixel. The bound deliberately allows slack so
/// it remains valid for every domain size, including ceil-div and odd sizes.
pub fn dual_kawase_sampling_radius(
    radius: f32,
    passes: u8,
    scale: f32,
) -> Result<u32, EffectValidationError> {
    let spec = DualKawaseBlurSpec::new(radius, passes, scale)?;
    let level_reach = (1u64 << spec.passes) - 1;
    let level_sum = level_reach as f64;
    let inverse_scale = 1.0 / f64::from(spec.scale);
    let reach = 3.0 * level_sum * (f64::from(spec.radius) + 5.0) * inverse_scale
        + 2.0 * inverse_scale
        + 2.0
        + 3.0 * inverse_scale;
    if !reach.is_finite() || reach > f64::from(u32::MAX) {
        return Err(EffectValidationError::FootprintOverflow);
    }
    Ok(reach.ceil() as u32)
}

/// Output pixels spanned by one texel of the coarsest Dual Kawase level.
///
/// Every level is `ceil_div(domain * scale, 2^level)` with its UVs stretched
/// across the whole texture, so the sampling lattice is anchored at the
/// capture domain origin. A domain whose edges sit on multiples of this value
/// keeps every level's texels on the same screen pixels however the effect
/// region grows or moves (Hyprland gets the same stability by blurring the
/// whole monitor).
pub fn dual_kawase_grid_alignment(passes: u8, scale: f32) -> u32 {
    let coarsest = 1u32 << u32::from(passes.min(16));
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (f64::from(coarsest) / f64::from(scale))
        .ceil()
        .clamp(1.0, 65_536.0) as u32
}

/// Kernel taps per side the Gaussian shader evaluates at the reduced size.
pub const GAUSSIAN_MAX_SUPPORT_TEXELS: u32 = 16;

/// Texels each side of the centre the Gaussian shader samples for `sigma`
/// (texels of the pass input). The shader uses the same expression.
pub fn gaussian_kernel_support_texels(sigma: f32) -> u32 {
    ((3.0 * f64::from(sigma.max(0.001))).ceil() as u32).clamp(1, GAUSSIAN_MAX_SUPPORT_TEXELS)
}

/// Source-space bound, in output pixels, for the compiled Gaussian chain.
///
/// The kernel reaches `ceil(3 * reduced_sigma)` texels of the reduced texture,
/// and one reduced texel spans `2^levels` output pixels. The remaining
/// `4 * 2^levels + 4` is the slack the Kawase bound also carries: the sampler's
/// linear-filtered texel cells, the 2x2 reductions' own footprint, and the
/// logical-to-physical conversions at the damage rectangle edges.
pub fn gaussian_sampling_radius(spec: GaussianBlurSpec) -> Result<u32, EffectValidationError> {
    GaussianBlurSpec::new(spec.sigma)?;
    let reduction = 1u64 << spec.reduction_levels();
    let support = u64::from(gaussian_kernel_support_texels(spec.reduced_sigma()));
    let reach = support * reduction + 4 * reduction + 4;
    u32::try_from(reach).map_err(|_| EffectValidationError::FootprintOverflow)
}

/// Output pixels spanned by one texel of the reduced Gaussian texture.
pub fn gaussian_grid_alignment(spec: GaussianBlurSpec) -> u32 {
    1u32 << spec.reduction_levels()
}

pub(crate) fn node_footprint(
    kind: &EffectNodeKind,
) -> Result<EffectFootprint, EffectValidationError> {
    match kind {
        EffectNodeKind::Source(_) => Ok(EffectFootprint::ZERO),
        EffectNodeKind::DualKawaseBlur(spec) => Ok(EffectFootprint::symmetric(
            dual_kawase_sampling_radius(spec.radius, spec.passes, spec.scale)?,
        )
        .with_grid_alignment(dual_kawase_grid_alignment(spec.passes, spec.scale))),
        EffectNodeKind::GaussianBlur(spec) => {
            Ok(EffectFootprint::symmetric(gaussian_sampling_radius(*spec)?)
                .with_grid_alignment(gaussian_grid_alignment(*spec)))
        }
        EffectNodeKind::ColorMatrix(spec) => {
            spec.validate()?;
            Ok(EffectFootprint::ZERO)
        }
        EffectNodeKind::Tint(spec) => {
            if spec.color.iter().all(|value| value.is_finite()) && spec.amount.is_finite() {
                Ok(EffectFootprint::ZERO)
            } else {
                Err(EffectValidationError::NonFiniteValue)
            }
        }
        EffectNodeKind::Noise(spec) => {
            if spec.amount.is_finite() {
                Ok(EffectFootprint::ZERO)
            } else {
                Err(EffectValidationError::NonFiniteValue)
            }
        }
        EffectNodeKind::CustomFragment(spec) => {
            spec.validate()?;
            Ok(spec.declared_footprint)
        }
        EffectNodeKind::Blend(spec) => {
            if spec.opacity.is_finite() && (0.0..=1.0).contains(&spec.opacity) {
                Ok(EffectFootprint::ZERO)
            } else {
                Err(EffectValidationError::NonFiniteValue)
            }
        }
        EffectNodeKind::Mask(_) => Ok(EffectFootprint::ZERO),
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;

    #[test]
    fn dual_kawase_footprint_is_monotonic_for_radius() {
        let smaller = dual_kawase_sampling_radius(2.0, 2, 1.0).unwrap();
        let larger = dual_kawase_sampling_radius(4.0, 2, 1.0).unwrap();
        assert!(larger >= smaller);
    }

    #[test]
    fn dual_kawase_footprint_is_monotonic_for_passes() {
        let fewer = dual_kawase_sampling_radius(4.0, 1, 1.0).unwrap();
        let more = dual_kawase_sampling_radius(4.0, 2, 1.0).unwrap();
        assert!(more >= fewer);
    }

    #[test]
    fn custom_fragment_requires_a_declared_footprint() {
        let shader = ShaderModuleId::new(1).unwrap();
        let input = EffectNodeId::new(1).unwrap();
        let spec = CustomFragmentSpec {
            shader,
            declared_footprint: EffectFootprint::ZERO,
            uniforms: Vec::new(),
            auxiliary_inputs: Vec::new(),
        };
        let node = EffectNode::custom_fragment(EffectNodeId::new(2).unwrap(), input, spec);
        assert!(node.is_ok());
    }

    #[test]
    fn local_builtins_have_zero_stage_sampling_radius() {
        let color = EffectNodeKind::ColorMatrix(ColorMatrixSpec {
            matrix: [1.0; 16],
            bias: [0.0; 4],
        });
        let tint = EffectNodeKind::Tint(TintSpec::WHITE);
        let noise = EffectNodeKind::Noise(NoiseSpec::new(NoiseKind::Hash, 0.2).unwrap());
        assert_eq!(node_footprint(&color).unwrap(), EffectFootprint::ZERO);
        assert_eq!(node_footprint(&tint).unwrap(), EffectFootprint::ZERO);
        assert_eq!(node_footprint(&noise).unwrap(), EffectFootprint::ZERO);
    }

    #[test]
    fn mask_and_blend_preserve_input_dependency_footprints() {
        let source = EffectNodeId::new(1).unwrap();
        let blur = EffectNodeId::new(2).unwrap();
        let mask = EffectNodeId::new(3).unwrap();
        let blend = EffectNodeId::new(4).unwrap();
        let program = EffectProgram {
            id: EffectProgramId::new(1).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::Backdrop),
                EffectNode::dual_kawase(
                    blur,
                    source,
                    DualKawaseBlurSpec::new(4.0, 1, 1.0).unwrap(),
                ),
                EffectNode::mask(
                    mask,
                    blur,
                    MaskSpec {
                        mode: MaskMode::Alpha,
                    },
                ),
                EffectNode::blend(
                    blend,
                    vec![mask, source],
                    BlendSpec::new(BlendMode::SourceOver, 1.0).unwrap(),
                ),
            ],
            output: blend,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Preserve,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        };
        let validated = validate_effect_program(program).unwrap();
        assert_eq!(
            validated.aggregate_footprint,
            EffectFootprint::symmetric(dual_kawase_sampling_radius(4.0, 1, 1.0).unwrap())
                .with_grid_alignment(dual_kawase_grid_alignment(1, 1.0))
        );
    }

    #[test]
    fn gaussian_spec_rejects_non_positive_non_finite_and_oversized_sigma() {
        for sigma in [
            0.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            MAX_GAUSSIAN_BLUR_SIGMA + 1.0,
        ] {
            assert!(GaussianBlurSpec::new(sigma).is_err(), "{sigma}");
        }
        assert!(GaussianBlurSpec::new(0.25).is_ok());
        assert!(GaussianBlurSpec::new(MAX_GAUSSIAN_BLUR_SIGMA).is_ok());
    }

    #[test]
    fn gaussian_reduction_keeps_the_pass_kernel_narrow_for_any_sigma() {
        for (sigma, levels) in [
            (0.5, 0),
            (5.0, 0),
            (5.01, 1),
            (10.0, 1),
            (10.01, 2),
            (40.0, 3),
            (MAX_GAUSSIAN_BLUR_SIGMA, 6),
        ] {
            let spec = GaussianBlurSpec::new(sigma).unwrap();
            assert_eq!(spec.reduction_levels(), levels, "sigma {sigma}");
            assert!(spec.reduced_sigma() <= GAUSSIAN_MAX_PASS_SIGMA_TEXELS);
            let rebuilt = spec.reduced_sigma() * f32::from(1u16 << levels);
            assert!((rebuilt - sigma).abs() <= sigma * 1e-6, "sigma {sigma}");
        }
    }

    #[test]
    fn gaussian_footprint_grows_with_sigma_and_covers_three_sigma() {
        let mut previous = 0;
        for sigma in [0.5_f32, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0] {
            let spec = GaussianBlurSpec::new(sigma).unwrap();
            let radius = gaussian_sampling_radius(spec).unwrap();
            assert!(radius >= previous, "sigma {sigma} shrank the footprint");
            assert!(
                f64::from(radius) >= 3.0 * f64::from(sigma),
                "sigma {sigma} radius {radius} is under three sigma"
            );
            previous = radius;
            let footprint = node_footprint(&EffectNodeKind::GaussianBlur(spec)).unwrap();
            assert_eq!(footprint.sample_radius_x, radius);
            assert_eq!(footprint.sample_radius_y, radius);
            assert_eq!(footprint.grid_alignment, 1 << spec.reduction_levels());
        }
    }

    #[test]
    fn blur_kind_decodes_only_the_known_wire_values() {
        assert_eq!(BlurKind::from_wire(0), Some(BlurKind::Kawase));
        assert_eq!(BlurKind::from_wire(1), Some(BlurKind::Gaussian));
        assert_eq!(BlurKind::from_wire(2), None);
        assert_eq!(BlurKind::default(), BlurKind::Kawase);
    }

    #[test]
    fn gaussian_kernel_support_matches_the_shader_cap() {
        assert_eq!(gaussian_kernel_support_texels(0.0001), 1);
        assert_eq!(gaussian_kernel_support_texels(1.0), 3);
        assert_eq!(gaussian_kernel_support_texels(5.0), 15);
        assert_eq!(
            gaussian_kernel_support_texels(50.0),
            GAUSSIAN_MAX_SUPPORT_TEXELS
        );
    }
}
