#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_program_model_is_renderer_independent() {
        let source = EffectNodeId::new(1).unwrap();
        let blur = EffectNodeId::new(2).unwrap();
        let program = EffectProgram {
            id: EffectProgramId::new(1).unwrap(),
            nodes: vec![
                EffectNode::source(source, EffectSource::Backdrop),
                EffectNode::dual_kawase(
                    blur,
                    source,
                    DualKawaseBlurSpec::new(4.0, 2, 1.0).unwrap(),
                ),
            ],
            output: blur,
            working_space: EffectWorkingSpace::LinearSrgb,
            alpha_mode: EffectAlphaMode::Opaque,
            outsets: EffectOutsets::ZERO,
            frame_demand: EffectFrameDemand::OnDamage,
            failure_policy: EffectFailurePolicy::Passthrough,
        };

        assert_eq!(program.nodes.len(), 2);
    }

    #[test]
    fn coverage_opacity_defaults_opaque_and_clamps() {
        assert_eq!(EffectCoverage::default().composite_opacity(), 1.0);
        let fade = |opacity| EffectCoverage {
            blur_level: 0,
            liquid_glass: 0.0,
            glass_style: Default::default(),
            opacity,
            ..EffectCoverage::default()
        };
        assert_eq!(fade(0.25).composite_opacity(), 0.25);
        assert_eq!(fade(1.5).composite_opacity(), 1.0);
        assert_eq!(fade(-1.0).composite_opacity(), 0.0);
        assert_eq!(fade(f64::NAN).composite_opacity(), 1.0);
        assert!(!fade(0.5).is_enabled());
    }

    #[test]
    fn analytic_coverage_cpu_reference_handles_shapes_union_and_translation() {
        let rounded_rect = EffectCoverageRoundedRect {
            x: 10.25,
            y: 20.5,
            width: 72.0,
            height: 34.0,
            radius: 17.0,
        };
        let triangle = EffectCoverageTriangle {
            a: [42.0, 54.0],
            b: [54.0, 54.0],
            c: [48.0, 64.0],
        };
        let rect_only = EffectCoverage {
            blur_level: 0,
            liquid_glass: 0.0,
            glass_style: Default::default(),
            opacity: 1.0,
            rounded_rect: Some(rounded_rect),
            triangle: None,
        };
        assert_eq!(EffectCoverage::default().coverage_at(0.0, 0.0, 0.5), 1.0);
        assert_eq!(rect_only.coverage_at(46.0, 37.5, 0.5), 1.0);
        assert_eq!(rect_only.coverage_at(9.0, 37.5, 0.5), 0.0);
        let fractional = rect_only.coverage_at(10.25, 37.5, 0.5);
        assert!((0.0..1.0).contains(&fractional));

        let union = EffectCoverage {
            blur_level: 0,
            liquid_glass: 0.0,
            glass_style: Default::default(),
            opacity: 1.0,
            rounded_rect: Some(rounded_rect),
            triangle: Some(triangle),
        };
        assert_eq!(union.coverage_at(48.0, 60.0, 0.5), 1.0);
        assert_eq!(union.coverage_at(9.0, 37.5, 0.5), 0.0);
        assert_eq!(
            union.translated(100.0, -5.0).unwrap().triangle.unwrap().c,
            [148.0, 59.0]
        );
    }

    #[test]
    fn global_glass_rim_is_wide_on_windows_and_held_in_on_small_shapes() {
        let band = |radius: f64, width: f64, height: f64| {
            EffectCoverage {
                liquid_glass: 1.0,
                glass_style: LiquidGlassStyle::global_for(radius, width, height),
                rounded_rect: Some(EffectCoverageRoundedRect {
                    x: 0.0,
                    y: 0.0,
                    width,
                    height,
                    radius,
                }),
                ..EffectCoverage::default()
            }
            .glass_bezel()
        };
        // A window with 12 px corners gets three times the usual rim.
        assert!((band(12.0, 1400.0, 800.0) - 28.8).abs() < 0.05);
        // A 30 px pill keeps its rim to half of its half-height.
        assert!((band(15.0, 120.0, 30.0) - 7.5).abs() < 0.05);
    }

    #[test]
    fn liquid_glass_needs_a_rounded_rect_and_reaches_one_bezel_around_it() {
        let rect = |radius| EffectCoverageRoundedRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
            radius,
        };
        let glass = |strength: f32, rounded_rect| EffectCoverage {
            liquid_glass: strength,
            glass_style: Default::default(),
            rounded_rect,
            ..EffectCoverage::default()
        };
        // Off, non-finite, shapeless and triangle-only coverage never refract.
        assert_eq!(glass(0.0, Some(rect(20.0))).glass_reach(), 0);
        assert_eq!(glass(f32::NAN, Some(rect(20.0))).glass_strength(), 0.0);
        assert_eq!(glass(1.0, None).glass_strength(), 0.0);
        let triangle_only = EffectCoverage {
            liquid_glass: 1.0,
            glass_style: Default::default(),
            triangle: Some(EffectCoverageTriangle {
                a: [0.0, 0.0],
                b: [10.0, 0.0],
                c: [0.0, 10.0],
            }),
            ..EffectCoverage::default()
        };
        assert_eq!(triangle_only.glass_reach(), 0);
        // The strength clamps; the bezel follows the radius but never passes
        // half the short side, nor drops below 6.
        assert_eq!(glass(3.0, Some(rect(20.0))).glass_strength(), 1.0);
        assert_eq!(glass(1.0, Some(rect(20.0))).glass_bezel(), 16.0);
        assert_eq!(glass(1.0, Some(rect(0.0))).glass_bezel(), 6.0);
        assert_eq!(glass(1.0, Some(rect(200.0))).glass_bezel(), 50.0);
        // The reach is the strongest read of the Snell lens: a 16 unit band
        // shifts up to 2.42 bands at a corner plus the refracted and body
        // reads, scaled by the strength, rounded up, plus a margin of two.
        assert_eq!(glass(0.5, Some(rect(20.0))).glass_reach(), 25);
        assert_eq!(glass(1.0, Some(rect(20.0))).glass_reach(), 47);
    }

    #[test]
    fn liquid_glass_style_clamps_and_widens_the_reach_it_allows() {
        let styled = |style| EffectCoverage {
            liquid_glass: 1.0,
            rounded_rect: Some(EffectCoverageRoundedRect {
                x: 0.0,
                y: 0.0,
                width: 400.0,
                height: 300.0,
                radius: 20.0,
            }),
            glass_style: style,
            ..EffectCoverage::default()
        };
        assert_eq!(LiquidGlassStyle::default(), LiquidGlassStyle::DEFAULT);
        let wild = LiquidGlassStyle {
            refraction: 9.0,
            dispersion: -1.0,
            highlight: f32::NAN,
            bezel: 0.0,
            light_angle: 725.0,
        }
        .clamped();
        assert_eq!(wild.refraction, 2.0);
        assert_eq!(wild.dispersion, 0.0);
        assert_eq!(wild.highlight, 1.0);
        assert_eq!(wild.bezel, 0.25);
        assert_eq!(wild.light_angle, 5.0);
        // 225 degrees is the top left, 270 the top (screen y grows downwards).
        let [x, y] = styled(LiquidGlassStyle::DEFAULT).glass_light();
        assert!((x + 0.7071).abs() < 1e-3 && (y + 0.7071).abs() < 1e-3);
        let [x, y] = styled(LiquidGlassStyle {
            light_angle: 270.0,
            ..LiquidGlassStyle::DEFAULT
        })
        .glass_light();
        assert!(x.abs() < 1e-5 && (y + 1.0).abs() < 1e-5);
        // A wider rim and a stronger refraction read from further away, and the
        // reach always covers the largest shift the shader can make.
        let base = styled(LiquidGlassStyle::DEFAULT);
        let strong = styled(LiquidGlassStyle {
            refraction: 2.0,
            bezel: 2.0,
            dispersion: 0.5,
            ..LiquidGlassStyle::DEFAULT
        });
        assert_eq!(base.glass_bezel(), 16.0);
        assert_eq!(strong.glass_bezel(), 32.0);
        assert!(strong.glass_reach() > base.glass_reach());
        for coverage in [base, strong] {
            assert!(coverage.glass_reach() as f32 > coverage.glass_max_shift());
        }
    }

    #[test]
    fn parameter_block_rejects_duplicate_and_non_finite_values() {
        use super::super::parameters::{EffectParameterBlock, EffectUniformValue};
        use super::EffectParameterId;

        let parameter = EffectParameterId::new(1).unwrap();
        let mut block = EffectParameterBlock::default();
        block
            .insert(parameter, EffectUniformValue::Float(1.0))
            .unwrap();
        assert!(
            block
                .insert(parameter, EffectUniformValue::Float(2.0))
                .is_err()
        );
        assert!(
            EffectParameterBlock::from_values([(
                EffectParameterId::new(2).unwrap(),
                EffectUniformValue::Vec2([f32::NAN, 0.0]),
            )])
            .is_err()
        );
    }

    #[test]
    fn premultiplied_mask_scales_rgb_and_alpha_without_nan() {
        let input = PremultipliedRgba::new(0.4, 0.2, 0.1, 0.5);
        assert_eq!(
            input.apply_mask(0.25, MaskMode::Alpha),
            PremultipliedRgba::new(0.1, 0.05, 0.025, 0.125)
        );
        assert_eq!(
            PremultipliedRgba::new(0.0, 0.0, 0.0, 0.0).apply_mask(1.0, MaskMode::InvertedAlpha),
            PremultipliedRgba::TRANSPARENT
        );
    }

    #[test]
    fn mask_inverted_is_the_same_coverage_operation_as_normal_mask() {
        let input = PremultipliedRgba::new(0.8, 0.4, 0.2, 0.8);
        for alpha in [0.0, 0.25, 0.5, 1.0] {
            let normal = input.apply_mask(alpha, MaskMode::Alpha);
            let inverted = input.apply_mask(1.0 - alpha, MaskMode::InvertedAlpha);
            assert_eq!(normal, inverted);
            assert!(
                [inverted.r, inverted.g, inverted.b, inverted.a]
                    .into_iter()
                    .all(f32::is_finite)
            );
        }
        assert_eq!(
            PremultipliedRgba::new(0.8, 0.8, 0.8, 1.0).apply_mask(0.25, MaskMode::Alpha),
            PremultipliedRgba::new(0.8, 0.8, 0.8, 1.0).apply_mask(0.75, MaskMode::InvertedAlpha)
        );
    }

    #[test]
    fn premultiplied_blend_modes_are_finite_and_source_over_is_exact() {
        let destination = PremultipliedRgba::new(0.2, 0.1, 0.05, 0.5);
        let source = PremultipliedRgba::new(0.4, 0.2, 0.1, 0.5);
        let result = destination.blend(source, BlendMode::SourceOver, 1.0);
        assert_eq!(result, PremultipliedRgba::new(0.5, 0.25, 0.125, 0.75));
        for mode in [BlendMode::Add, BlendMode::Multiply, BlendMode::Screen] {
            let result = destination.blend(source, mode, 0.75);
            assert!(
                [result.r, result.g, result.b, result.a]
                    .into_iter()
                    .all(f32::is_finite)
            );
        }
    }

    #[test]
    fn premultiplied_reference_sanitizes_builtin_extremes() {
        for alpha in [0.0, 0.25, 0.5, 1.0] {
            for mode in [BlendMode::Add, BlendMode::Multiply, BlendMode::Screen] {
                let result = PremultipliedRgba::new(2.0, -1.0, 4.0, alpha).blend(
                    PremultipliedRgba::new(3.0, -2.0, 5.0, alpha),
                    mode,
                    1.0,
                );
                assert!(
                    [result.r, result.g, result.b, result.a]
                        .into_iter()
                        .all(f32::is_finite)
                );
                assert!((0.0..=1.0).contains(&result.a));
                assert!(result.r >= 0.0 && result.r <= result.a);
                assert!(result.g >= 0.0 && result.g <= result.a);
                assert!(result.b >= 0.0 && result.b <= result.a);
            }
            let negative_bias = PremultipliedRgba::new(-4.0, 2.0, -1.0, alpha);
            assert_eq!(negative_bias.r, 0.0);
            assert!(negative_bias.g <= negative_bias.a);
            let noisy = PremultipliedRgba::new(4.0, -3.0, 2.0, alpha);
            assert!(noisy.r <= noisy.a && noisy.g >= 0.0 && noisy.b <= noisy.a);
        }
    }

    #[test]
    fn opaque_alpha_is_forced_only_at_the_explicit_boundary() {
        let input = PremultipliedRgba::new(0.1, 0.05, 0.02, 0.25);
        assert_eq!(input.with_alpha_mode(EffectAlphaMode::Preserve), input);
        assert_eq!(input.with_alpha_mode(EffectAlphaMode::Opaque).a, 1.0);
    }

    #[test]
    fn premultiplied_srgb_round_trip_preserves_saturated_straight_color() {
        for alpha in [0.0, 0.25, 0.5, 1.0] {
            let input = PremultipliedRgba::new(0.8 * alpha, 0.2 * alpha, 0.05 * alpha, alpha);
            let round_trip = input.decode_srgb().encode_srgb();
            if alpha == 0.0 {
                assert_eq!(round_trip, PremultipliedRgba::TRANSPARENT);
            } else {
                assert!((round_trip.r - input.r).abs() < 0.0001);
                assert!((round_trip.g - input.g).abs() < 0.0001);
                assert!((round_trip.b - input.b).abs() < 0.0001);
                assert_eq!(round_trip.a, alpha);
            }
        }
    }

    #[test]
    fn linear_kawase_reference_decodes_each_sample_before_averaging() {
        let samples = [
            PremultipliedRgba::new(0.0, 0.0, 0.0, 1.0),
            PremultipliedRgba::new(1.0, 1.0, 1.0, 1.0),
            PremultipliedRgba::new(0.0, 0.0, 0.0, 1.0),
            PremultipliedRgba::new(1.0, 1.0, 1.0, 1.0),
        ];
        let decoded = samples.map(PremultipliedRgba::decode_srgb);
        let average = PremultipliedRgba::new(
            decoded.iter().map(|sample| sample.r).sum::<f32>() * 0.25,
            decoded.iter().map(|sample| sample.g).sum::<f32>() * 0.25,
            decoded.iter().map(|sample| sample.b).sum::<f32>() * 0.25,
            decoded.iter().map(|sample| sample.a).sum::<f32>() * 0.25,
        );
        let encoded_average = PremultipliedRgba::new(0.5, 0.5, 0.5, 1.0).decode_srgb();
        assert!(average.r > encoded_average.r);
    }
}
use std::num::{NonZeroU16, NonZeroU64};

pub const MAX_EFFECT_PROGRAM_NODES: usize = 32;
pub const MAX_EFFECT_INSTANCES_PER_OUTPUT: usize = 128;
pub const MAX_EFFECT_UNIFORMS_PER_SHADER: usize = 64;
pub const MAX_EFFECT_AUX_TEXTURES_PER_SHADER: usize = 8;
pub const MAX_EFFECT_BLUR_PASSES: u8 = 8;
pub const MAX_EFFECT_REGION_RECTS: usize = 128;
pub const MAX_EFFECT_PROGRAMS: usize = 256;
pub const MAX_EFFECT_SHADER_SOURCE_BYTES: usize = 256 * 1024;

pub const BUILTIN_EFFECT_PROGRAM_ID: u64 = 1;
pub const INTERNAL_EFFECT_SHADER_MODULE_DOWNSAMPLE: u64 = 1001;
pub const INTERNAL_EFFECT_SHADER_MODULE_UPSAMPLE: u64 = 1002;
pub const INTERNAL_EFFECT_SHADER_MODULE_COPY: u64 = 1003;
pub const INTERNAL_EFFECT_SHADER_MODULE_COMPOSITE: u64 = 1004;
pub const INTERNAL_EFFECT_SHADER_MODULE_FRAGMENT: u64 = 1005;
pub const INTERNAL_EFFECT_SHADER_MODULE_MASK: u64 = 1006;
pub const INTERNAL_EFFECT_SHADER_MODULE_BLEND: u64 = 1007;
pub const INTERNAL_EFFECT_SHADER_MODULE_IDS: &[u64] = &[
    INTERNAL_EFFECT_SHADER_MODULE_DOWNSAMPLE,
    INTERNAL_EFFECT_SHADER_MODULE_UPSAMPLE,
    INTERNAL_EFFECT_SHADER_MODULE_COPY,
    INTERNAL_EFFECT_SHADER_MODULE_COMPOSITE,
    INTERNAL_EFFECT_SHADER_MODULE_FRAGMENT,
    INTERNAL_EFFECT_SHADER_MODULE_MASK,
    INTERNAL_EFFECT_SHADER_MODULE_BLEND,
];

macro_rules! typed_id {
    ($name:ident, $raw:ty, $inner:ty) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $name($inner);

        impl $name {
            pub const fn new(value: $raw) -> Option<Self> {
                match <$inner>::new(value) {
                    Some(value) => Some(Self(value)),
                    None => None,
                }
            }

            pub const fn get(self) -> $raw {
                self.0.get()
            }
        }
    };
}

typed_id!(EffectProgramId, u64, NonZeroU64);
typed_id!(EffectInstanceId, u64, NonZeroU64);
typed_id!(EffectNodeId, u16, NonZeroU16);
typed_id!(EffectParameterId, u16, NonZeroU16);
typed_id!(ShaderModuleId, u64, NonZeroU64);
typed_id!(StaticTextureId, u64, NonZeroU64);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum EffectWorkingSpace {
    OutputEncodedSrgb,
    LinearSrgb,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectAlphaMode {
    Opaque,
    Preserve,
}

/// Deepest fixed blur a surface can request through its coverage.
pub const MAX_COVERAGE_BLUR_LEVEL: u32 = 6;

/// A bounded analytic refinement applied at the final effect composite.
/// Coordinates use output-local logical units and retain subpixel precision.
/// `opacity` scales the final composite (a client-driven blur fade); it only
/// applies while a shape is set, like the rest of the refinement.
/// `blur_level` (0 = follow the material, else 1..=6 Dual Kawase levels)
/// selects a fixed-depth blur for the surface, so one surface can blur wider
/// than the global material without changing it for everything else.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectCoverage {
    pub rounded_rect: Option<EffectCoverageRoundedRect>,
    pub triangle: Option<EffectCoverageTriangle>,
    pub opacity: f64,
    pub blur_level: u8,
    /// Liquid Glass strength, `0.0` (off) to `1.0`. When positive the final
    /// composite refracts the blurred backdrop along the rounded rectangle's
    /// rim and adds a specular highlight; it needs a rounded rectangle and
    /// does nothing for a triangle-only coverage.
    pub liquid_glass: f32,
    /// Look of the Liquid Glass lens; the defaults are the original look.
    pub glass_style: LiquidGlassStyle,
}

impl Default for EffectCoverage {
    fn default() -> Self {
        Self {
            rounded_rect: None,
            triangle: None,
            opacity: 1.0,
            blur_level: 0,
            liquid_glass: 0.0,
            glass_style: LiquidGlassStyle::DEFAULT,
        }
    }
}

/// Adjustable look of the Liquid Glass lens, set per surface with
/// `set_liquid_glass_style`. Every field is clamped to its range by
/// [`LiquidGlassStyle::clamped`], which is what the renderer uses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiquidGlassStyle {
    /// Scales how far the rim reads from inside, `0.0..=2.0`.
    pub refraction: f32,
    /// Per-channel spread of that read at full strength, `0.0..=0.5`.
    pub dispersion: f32,
    /// Brightness of the specular line and its glow, `0.0..=2.0`.
    pub highlight: f32,
    /// Scales the rim width, `0.25..=2.0`.
    pub bezel: f32,
    /// Where the light comes from, in degrees clockwise from the right edge
    /// of the screen: 225 is the top left, 270 the top.
    pub light_angle: f32,
}

impl LiquidGlassStyle {
    pub const DEFAULT: Self = Self {
        refraction: 1.0,
        dispersion: 0.10,
        highlight: 1.0,
        bezel: 1.0,
        light_angle: 225.0,
    };

    /// The soft look picked by eye for the material's global glass.
    pub const GLOBAL: Self = Self {
        refraction: 1.0,
        dispersion: 0.05,
        highlight: 1.0,
        bezel: 1.0,
        light_angle: 315.0,
    };

    /// The global glass style for a shape: a wide rim on large shapes like
    /// windows (at most 32 px, or the text behind smears), held to half the
    /// shorter half-side on small ones so a pill does not turn into a bevel.
    pub fn global_for(radius: f64, width: f64, height: f64) -> Self {
        let half_short = (width.min(height) * 0.5).max(1.0);
        let base = (radius * 0.8).max(6.0);
        let band = (base * 3.0).min(half_short * 0.5).min(32.0).max(6.0);
        Self {
            bezel: (band / base).clamp(0.25, 3.0) as f32,
            ..Self::GLOBAL
        }
    }

    /// The style with every field finite and inside its range; a non-finite
    /// field falls back to its default.
    pub fn clamped(self) -> Self {
        let pick = |value: f32, default: f32, min: f32, max: f32| {
            if value.is_finite() {
                value.clamp(min, max)
            } else {
                default
            }
        };
        let default = Self::DEFAULT;
        Self {
            refraction: pick(self.refraction, default.refraction, 0.0, 2.0),
            dispersion: pick(self.dispersion, default.dispersion, 0.0, 0.5),
            highlight: pick(self.highlight, default.highlight, 0.0, 2.0),
            bezel: pick(self.bezel, default.bezel, 0.25, 3.0),
            light_angle: if self.light_angle.is_finite() {
                self.light_angle.rem_euclid(360.0)
            } else {
                default.light_angle
            },
        }
    }
}

impl Default for LiquidGlassStyle {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectCoverageRoundedRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectCoverageTriangle {
    pub a: [f64; 2],
    pub b: [f64; 2],
    pub c: [f64; 2],
}

impl EffectCoverage {
    pub fn is_enabled(&self) -> bool {
        self.rounded_rect.is_some() || self.triangle.is_some()
    }

    /// Liquid Glass strength the final composite applies: `liquid_glass`
    /// clamped to `0.0..=1.0`, and `0.0` without a rounded rectangle to
    /// refract along.
    pub fn glass_strength(&self) -> f32 {
        if self.rounded_rect.is_some() && self.liquid_glass.is_finite() {
            self.liquid_glass.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Width of the refracting rim of the Liquid Glass lens, in the shape's own
    /// units: 80% of the corner radius scaled by the style's `bezel`, at least
    /// 6, and never more than half the shorter side.
    pub fn glass_bezel(&self) -> f32 {
        let Some(rect) = self.rounded_rect else {
            return 0.0;
        };
        let half_short = (rect.width.min(rect.height) * 0.5).max(1.0);
        let scale = f64::from(self.glass_style.clamped().bezel);
        (rect.radius * 0.8 * scale).max(6.0).min(half_short) as f32
    }

    /// Per-channel spread of the refraction at the current strength.
    pub fn glass_spread(&self) -> f32 {
        self.glass_style.clamped().dispersion * self.glass_strength()
    }

    /// Unit vector from the lens towards its light, in screen coordinates
    /// (y grows downwards).
    pub fn glass_light(&self) -> [f32; 2] {
        let angle = self.glass_style.clamped().light_angle.to_radians();
        [angle.cos(), angle.sin()]
    }

    /// Farthest the refraction reads from the pixel it writes, in the shape's
    /// units. The Snell lens shifts a rim pixel inward by its band times the
    /// lens scale, up to 2.42 bands at a corner (the corner term of the
    /// surface normal), adds the refracted read of `0.2 * refraction` bands
    /// widened by the dispersion of the reddest channel, and the body
    /// refraction reads up to `10 * 0.2 * refraction` further; all of it
    /// scales with the strength.
    pub fn glass_max_shift(&self) -> f32 {
        let strength = self.glass_strength();
        if strength <= 0.0 {
            return 0.0;
        }
        let style = self.glass_style.clamped();
        let half_short = self
            .rounded_rect
            .map_or(1.0, |rect| (rect.width.min(rect.height) * 0.5).max(1.0))
            as f32;
        let band = self.glass_bezel().min(half_short * 0.9).max(0.1);
        let lens_scale = 2.0 * style.refraction / (1.0 + style.refraction);
        let snell = 0.2 * style.refraction;
        let fringe = (self.glass_spread() * 2.0).clamp(0.0, 1.0) * 0.3;
        strength * (band * lens_scale * (2.42 + snell * (1.0 + fringe)) + 10.0 * snell)
    }

    /// How far, in whole logical pixels, the glass composite reads from its
    /// input away from the pixel it writes, so a repaint of a region needs
    /// the input valid this far around the region.
    pub fn glass_reach(&self) -> u32 {
        if self.glass_strength() > 0.0 {
            self.glass_max_shift().ceil() as u32 + 2
        } else {
            0
        }
    }

    /// Multiplier for the final composite: the client's fade, clamped.
    pub fn composite_opacity(&self) -> f32 {
        if self.opacity.is_finite() {
            self.opacity.clamp(0.0, 1.0) as f32
        } else {
            1.0
        }
    }

    pub fn translated(&self, dx: f64, dy: f64) -> Option<Self> {
        if !dx.is_finite() || !dy.is_finite() {
            return None;
        }
        let mut translated = self.clone();
        if let Some(rect) = &mut translated.rounded_rect {
            rect.x += dx;
            rect.y += dy;
            if !rect.x.is_finite() || !rect.y.is_finite() {
                return None;
            }
        }
        if let Some(triangle) = &mut translated.triangle {
            for point in [&mut triangle.a, &mut triangle.b, &mut triangle.c] {
                point[0] += dx;
                point[1] += dy;
                if !point[0].is_finite() || !point[1].is_finite() {
                    return None;
                }
            }
        }
        Some(translated)
    }

    /// CPU reference for the final composite's analytic coverage equation.
    pub fn coverage_at(&self, x: f64, y: f64, aa_width: f64) -> f64 {
        if !self.is_enabled() || !x.is_finite() || !y.is_finite() {
            return 1.0;
        }
        let mut distance = f64::INFINITY;
        if let Some(rect) = self.rounded_rect {
            distance = distance.min(rounded_rect_signed_distance(rect, [x, y]));
        }
        if let Some(triangle) = self.triangle {
            distance = distance.min(triangle_signed_distance(triangle, [x, y]));
        }
        let width = if aa_width.is_finite() {
            aa_width.max(1.0e-5)
        } else {
            1.0e-5
        };
        let t = ((distance + width) / (2.0 * width)).clamp(0.0, 1.0);
        (1.0 - t * t * (3.0 - 2.0 * t)).clamp(0.0, 1.0)
    }
}

fn rounded_rect_signed_distance(rect: EffectCoverageRoundedRect, p: [f64; 2]) -> f64 {
    if ![rect.x, rect.y, rect.width, rect.height, rect.radius]
        .into_iter()
        .all(f64::is_finite)
        || rect.width <= 0.0
        || rect.height <= 0.0
        || rect.radius < 0.0
    {
        return f64::INFINITY;
    }
    let half = [rect.width * 0.5, rect.height * 0.5];
    let center = [rect.x + half[0], rect.y + half[1]];
    let q = [
        (p[0] - center[0]).abs() - (half[0] - rect.radius),
        (p[1] - center[1]).abs() - (half[1] - rect.radius),
    ];
    let outside = [q[0].max(0.0), q[1].max(0.0)];
    outside[0].hypot(outside[1]) + q[0].max(q[1]).min(0.0) - rect.radius
}

fn triangle_signed_distance(triangle: EffectCoverageTriangle, p: [f64; 2]) -> f64 {
    let [a, b, c] = [triangle.a, triangle.b, triangle.c];
    let cross = |u: [f64; 2], v: [f64; 2]| u[0] * v[1] - u[1] * v[0];
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ac = [c[0] - a[0], c[1] - a[1]];
    let area = cross(ab, ac);
    if !area.is_finite() || area.abs() <= f64::EPSILON {
        return f64::INFINITY;
    }
    let edge_distance = |start: [f64; 2], end: [f64; 2]| {
        let edge = [end[0] - start[0], end[1] - start[1]];
        let length_squared = edge[0] * edge[0] + edge[1] * edge[1];
        if length_squared <= f64::EPSILON || !length_squared.is_finite() {
            return f64::INFINITY;
        }
        let relative = [p[0] - start[0], p[1] - start[1]];
        let t = ((relative[0] * edge[0] + relative[1] * edge[1]) / length_squared).clamp(0.0, 1.0);
        let delta = [relative[0] - edge[0] * t, relative[1] - edge[1] * t];
        delta[0].hypot(delta[1])
    };
    let d0 = cross([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]);
    let d1 = cross([c[0] - b[0], c[1] - b[1]], [p[0] - b[0], p[1] - b[1]]);
    let d2 = cross([a[0] - c[0], a[1] - c[1]], [p[0] - c[0], p[1] - c[1]]);
    let inside = (d0 >= 0.0 && d1 >= 0.0 && d2 >= 0.0) || (d0 <= 0.0 && d1 <= 0.0 && d2 <= 0.0);
    let distance = edge_distance(a, b)
        .min(edge_distance(b, c))
        .min(edge_distance(c, a));
    if inside { -distance } else { distance }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EffectOutsets {
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    pub left: u32,
}

impl EffectOutsets {
    pub const ZERO: Self = Self {
        top: 0,
        right: 0,
        bottom: 0,
        left: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EffectFootprint {
    pub sample_radius_x: u32,
    pub sample_radius_y: u32,
    pub output_outsets: EffectOutsets,
    /// Output-pixel lattice the capture domain must snap to (1 = none).
    /// Multi-resolution samplers such as Dual Kawase anchor their texel grid to
    /// the domain origin; snapping keeps that grid fixed on screen when the
    /// effect region moves or resizes, so unchanged backdrop pixels blur to
    /// identical results frame after frame.
    pub grid_alignment: u32,
}

impl EffectFootprint {
    pub const ZERO: Self = Self {
        sample_radius_x: 0,
        sample_radius_y: 0,
        output_outsets: EffectOutsets::ZERO,
        grid_alignment: 1,
    };

    pub const fn symmetric(radius: u32) -> Self {
        Self {
            sample_radius_x: radius,
            sample_radius_y: radius,
            output_outsets: EffectOutsets::ZERO,
            grid_alignment: 1,
        }
    }

    pub const fn with_grid_alignment(mut self, alignment: u32) -> Self {
        self.grid_alignment = if alignment == 0 { 1 } else { alignment };
        self
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            sample_radius_x: self.sample_radius_x.max(other.sample_radius_x),
            sample_radius_y: self.sample_radius_y.max(other.sample_radius_y),
            output_outsets: EffectOutsets {
                top: self.output_outsets.top.max(other.output_outsets.top),
                right: self.output_outsets.right.max(other.output_outsets.right),
                bottom: self.output_outsets.bottom.max(other.output_outsets.bottom),
                left: self.output_outsets.left.max(other.output_outsets.left),
            },
            grid_alignment: self.grid_alignment.max(other.grid_alignment),
        }
    }

    pub fn compose(self, stage: Self) -> Result<Self, EffectValidationError> {
        Ok(Self {
            sample_radius_x: self
                .sample_radius_x
                .checked_add(stage.sample_radius_x)
                .ok_or(EffectValidationError::FootprintOverflow)?,
            sample_radius_y: self
                .sample_radius_y
                .checked_add(stage.sample_radius_y)
                .ok_or(EffectValidationError::FootprintOverflow)?,
            output_outsets: EffectOutsets {
                top: self
                    .output_outsets
                    .top
                    .checked_add(stage.output_outsets.top)
                    .ok_or(EffectValidationError::FootprintOverflow)?,
                right: self
                    .output_outsets
                    .right
                    .checked_add(stage.output_outsets.right)
                    .ok_or(EffectValidationError::FootprintOverflow)?,
                bottom: self
                    .output_outsets
                    .bottom
                    .checked_add(stage.output_outsets.bottom)
                    .ok_or(EffectValidationError::FootprintOverflow)?,
                left: self
                    .output_outsets
                    .left
                    .checked_add(stage.output_outsets.left)
                    .ok_or(EffectValidationError::FootprintOverflow)?,
            },
            grid_alignment: self.grid_alignment.max(stage.grid_alignment),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectFrameDemand {
    OnDamage,
    Continuous,
    Manual,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectFailurePolicy {
    Passthrough,
    DisableInstance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectProgram {
    pub id: EffectProgramId,
    pub nodes: Vec<EffectNode>,
    pub output: EffectNodeId,
    pub working_space: EffectWorkingSpace,
    pub alpha_mode: EffectAlphaMode,
    pub outsets: EffectOutsets,
    pub frame_demand: EffectFrameDemand,
    pub failure_policy: EffectFailurePolicy,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectNode {
    pub id: EffectNodeId,
    pub inputs: Vec<EffectNodeId>,
    pub kind: EffectNodeKind,
}

impl EffectNode {
    pub fn source(id: EffectNodeId, source: EffectSource) -> Self {
        Self {
            id,
            inputs: Vec::new(),
            kind: EffectNodeKind::Source(source),
        }
    }

    pub fn dual_kawase(id: EffectNodeId, input: EffectNodeId, spec: DualKawaseBlurSpec) -> Self {
        Self {
            id,
            inputs: vec![input],
            kind: EffectNodeKind::DualKawaseBlur(spec),
        }
    }

    pub fn tint(id: EffectNodeId, input: EffectNodeId, spec: TintSpec) -> Self {
        Self {
            id,
            inputs: vec![input],
            kind: EffectNodeKind::Tint(spec),
        }
    }

    pub fn color_matrix(
        id: EffectNodeId,
        input: EffectNodeId,
        spec: ColorMatrixSpec,
    ) -> Result<Self, EffectValidationError> {
        spec.validate()?;
        Ok(Self {
            id,
            inputs: vec![input],
            kind: EffectNodeKind::ColorMatrix(spec),
        })
    }

    pub fn noise(id: EffectNodeId, input: EffectNodeId, spec: NoiseSpec) -> Self {
        Self {
            id,
            inputs: vec![input],
            kind: EffectNodeKind::Noise(spec),
        }
    }

    pub fn custom_fragment(
        id: EffectNodeId,
        input: EffectNodeId,
        spec: CustomFragmentSpec,
    ) -> Result<Self, EffectValidationError> {
        spec.validate()?;
        let mut inputs = vec![input];
        inputs.extend(spec.auxiliary_inputs.iter().copied());
        Ok(Self {
            id,
            inputs,
            kind: EffectNodeKind::CustomFragment(spec),
        })
    }

    pub fn blend(id: EffectNodeId, inputs: Vec<EffectNodeId>, spec: BlendSpec) -> Self {
        Self {
            id,
            inputs,
            kind: EffectNodeKind::Blend(spec),
        }
    }

    pub fn mask(id: EffectNodeId, input: EffectNodeId, spec: MaskSpec) -> Self {
        Self {
            id,
            inputs: vec![input],
            kind: EffectNodeKind::Mask(spec),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EffectNodeKind {
    Source(EffectSource),
    DualKawaseBlur(DualKawaseBlurSpec),
    ColorMatrix(ColorMatrixSpec),
    Tint(TintSpec),
    Noise(NoiseSpec),
    CustomFragment(CustomFragmentSpec),
    Blend(BlendSpec),
    Mask(MaskSpec),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectSource {
    Backdrop,
    TargetContent,
    StaticTexture(StaticTextureId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DualKawaseBlurSpec {
    pub radius: f32,
    pub passes: u8,
    pub scale: f32,
}

impl DualKawaseBlurSpec {
    pub fn new(radius: f32, passes: u8, scale: f32) -> Result<Self, EffectValidationError> {
        if !radius.is_finite() || !scale.is_finite() {
            return Err(EffectValidationError::NonFiniteValue);
        }
        if !radius.is_sign_positive() || radius == 0.0 {
            return Err(EffectValidationError::InvalidBlurRadius);
        }
        if !(1..=MAX_EFFECT_BLUR_PASSES).contains(&passes) {
            return Err(EffectValidationError::InvalidBlurPassCount);
        }
        if !(0.0625..=1.0).contains(&scale) {
            return Err(EffectValidationError::InvalidScale);
        }
        Ok(Self {
            radius,
            passes,
            scale,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorMatrixSpec {
    pub matrix: [f32; 16],
    pub bias: [f32; 4],
}

impl ColorMatrixSpec {
    pub const IDENTITY: Self = Self {
        matrix: [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
        bias: [0.0; 4],
    };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TintSpec {
    pub color: [f32; 4],
    pub amount: f32,
}

impl TintSpec {
    pub const WHITE: Self = Self {
        color: [1.0, 1.0, 1.0, 1.0],
        amount: 1.0,
    };

    pub fn new(color: [f32; 4], amount: f32) -> Result<Self, EffectValidationError> {
        if color.iter().all(|value| value.is_finite()) && amount.is_finite() {
            Ok(Self { color, amount })
        } else {
            Err(EffectValidationError::NonFiniteValue)
        }
    }
}

impl ColorMatrixSpec {
    pub(crate) fn validate(&self) -> Result<(), EffectValidationError> {
        if self
            .matrix
            .iter()
            .chain(self.bias.iter())
            .all(|v| v.is_finite())
        {
            Ok(())
        } else {
            Err(EffectValidationError::NonFiniteValue)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoiseKind {
    Hash,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoiseSpec {
    pub kind: NoiseKind,
    pub amount: f32,
}

impl NoiseSpec {
    pub fn new(kind: NoiseKind, amount: f32) -> Result<Self, EffectValidationError> {
        if amount.is_finite() {
            Ok(Self { kind, amount })
        } else {
            Err(EffectValidationError::NonFiniteValue)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlendMode {
    SourceOver,
    Add,
    Multiply,
    Screen,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlendSpec {
    pub mode: BlendMode,
    pub opacity: f32,
}

impl BlendSpec {
    pub fn new(mode: BlendMode, opacity: f32) -> Result<Self, EffectValidationError> {
        if opacity.is_finite() && (0.0..=1.0).contains(&opacity) {
            Ok(Self { mode, opacity })
        } else {
            Err(EffectValidationError::NonFiniteValue)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaskMode {
    Alpha,
    InvertedAlpha,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaskSpec {
    pub mode: MaskMode,
}

/// A finite premultiplied RGBA value used by the renderer-independent effect
/// math contract.  All channels are clamped to the normalized color range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PremultipliedRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl PremultipliedRgba {
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    pub fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        let a = finite_clamp(a);
        Self {
            r: finite_clamp(r).min(a),
            g: finite_clamp(g).min(a),
            b: finite_clamp(b).min(a),
            a,
        }
    }

    pub fn apply_mask(self, mask_alpha: f32, mode: MaskMode) -> Self {
        let coverage = match mode {
            MaskMode::Alpha => finite_clamp(mask_alpha),
            MaskMode::InvertedAlpha => finite_clamp(1.0 - mask_alpha),
        };
        Self::new(
            self.r * coverage,
            self.g * coverage,
            self.b * coverage,
            self.a * coverage,
        )
    }

    pub fn with_alpha_mode(self, mode: EffectAlphaMode) -> Self {
        match mode {
            EffectAlphaMode::Preserve => self,
            EffectAlphaMode::Opaque => Self::new(self.r, self.g, self.b, 1.0),
        }
    }

    /// Blend `source` over `destination` in premultiplied form.
    pub fn blend(self, source: Self, mode: BlendMode, opacity: f32) -> Self {
        let source_alpha = source.a * finite_clamp(opacity);
        let source = Self::new(
            source.r * finite_clamp(opacity),
            source.g * finite_clamp(opacity),
            source.b * finite_clamp(opacity),
            source_alpha,
        );
        let inverse_source_alpha = 1.0 - source.a;
        let alpha = source.a + self.a * inverse_source_alpha;
        let rgb = match mode {
            BlendMode::SourceOver => [
                source.r + self.r * inverse_source_alpha,
                source.g + self.g * inverse_source_alpha,
                source.b + self.b * inverse_source_alpha,
            ],
            BlendMode::Add => [self.r + source.r, self.g + source.g, self.b + source.b],
            BlendMode::Multiply | BlendMode::Screen => {
                let destination_straight = self.straight_rgb();
                let source_straight = source.straight_rgb();
                let blended = match mode {
                    BlendMode::Multiply => [
                        destination_straight[0] * source_straight[0],
                        destination_straight[1] * source_straight[1],
                        destination_straight[2] * source_straight[2],
                    ],
                    BlendMode::Screen => [
                        1.0 - (1.0 - destination_straight[0]) * (1.0 - source_straight[0]),
                        1.0 - (1.0 - destination_straight[1]) * (1.0 - source_straight[1]),
                        1.0 - (1.0 - destination_straight[2]) * (1.0 - source_straight[2]),
                    ],
                    _ => unreachable!(),
                };
                [
                    self.r * (1.0 - source.a)
                        + source.r * (1.0 - self.a)
                        + blended[0] * self.a * source.a,
                    self.g * (1.0 - source.a)
                        + source.g * (1.0 - self.a)
                        + blended[1] * self.a * source.a,
                    self.b * (1.0 - source.a)
                        + source.b * (1.0 - self.a)
                        + blended[2] * self.a * source.a,
                ]
            }
        };
        Self::new(rgb[0], rgb[1], rgb[2], alpha)
    }

    fn straight_rgb(self) -> [f32; 3] {
        if self.a <= f32::EPSILON {
            [0.0; 3]
        } else {
            [self.r / self.a, self.g / self.a, self.b / self.a]
        }
    }

    pub fn decode_srgb(self) -> Self {
        if self.a <= f32::EPSILON {
            return Self::TRANSPARENT;
        }
        let straight = self.straight_rgb();
        let linear = straight.map(srgb_decode);
        Self::new(
            linear[0] * self.a,
            linear[1] * self.a,
            linear[2] * self.a,
            self.a,
        )
    }

    pub fn encode_srgb(self) -> Self {
        if self.a <= f32::EPSILON {
            return Self::TRANSPARENT;
        }
        let straight = self.straight_rgb();
        let encoded = straight.map(srgb_encode);
        Self::new(
            encoded[0] * self.a,
            encoded[1] * self.a,
            encoded[2] * self.a,
            self.a,
        )
    }
}

pub fn srgb_decode(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

pub fn srgb_encode(value: f32) -> f32 {
    if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

fn finite_clamp(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CustomFragmentSpec {
    pub shader: ShaderModuleId,
    pub declared_footprint: EffectFootprint,
    pub uniforms: Vec<EffectUniformBinding>,
    pub auxiliary_inputs: Vec<EffectNodeId>,
}

impl CustomFragmentSpec {
    pub(crate) fn validate(&self) -> Result<(), EffectValidationError> {
        if self.uniforms.len() > MAX_EFFECT_UNIFORMS_PER_SHADER {
            return Err(EffectValidationError::TooManyUniforms);
        }
        if self.auxiliary_inputs.len() > MAX_EFFECT_AUX_TEXTURES_PER_SHADER {
            return Err(EffectValidationError::TooManyAuxTextures);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectUniformBinding {
    pub parameter: EffectParameterId,
    pub shader_name: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectValidationError {
    InvalidId,
    MissingOutputNode,
    MissingInputNode(EffectNodeId),
    DuplicateNodeId(EffectNodeId),
    UnsupportedStaticTexture(StaticTextureId),
    Cycle,
    InvalidArity { node: EffectNodeId },
    TooManyNodes,
    TooManyUniforms,
    TooManyAuxTextures,
    NonFiniteValue,
    InvalidParameterValue,
    InvalidBlurRadius,
    InvalidBlurPassCount,
    InvalidScale,
    FootprintOverflow,
}

impl std::fmt::Display for EffectValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for EffectValidationError {}
