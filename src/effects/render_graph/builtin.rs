use super::*;

pub fn builtin_background_blur_program_id() -> EffectProgramId {
    EffectProgramId::new(BUILTIN_EFFECT_PROGRAM_ID).expect("builtin effect program id is non-zero")
}

pub fn builtin_background_blur_program() -> ValidatedEffectProgram {
    builtin_background_material_program(
        crate::material::MaterialConfiguration::default()
            .effective()
            .expect("built-in material configuration validates"),
    )
}

pub(crate) const LAUNCHPAD_BLUR_LEVELS: std::ops::RangeInclusive<u8> = 1..=6;

pub(crate) fn launchpad_blur_program_id(level: u8) -> Option<EffectProgramId> {
    if !LAUNCHPAD_BLUR_LEVELS.contains(&level) {
        return None;
    }
    EffectProgramId::new(u64::MAX - u64::from(level))
}

/// The fixed-depth blur of one level. Only the acrylic of the global material
/// carries over, with its saturation and grain, so menus that pick their own
/// depth match the surfaces that follow the material.
pub(crate) fn launchpad_blur_program(
    level: u8,
    material: crate::material::EffectiveMaterial,
) -> ValidatedEffectProgram {
    // One Kawase level at the radius a 0.8 blur needs (about 3.3) taps further
    // apart than the detail it blurs, and prints shifted copies of fine text.
    // The lightest blur the global material runs is two levels at the smallest
    // radius, so level one is that instead.
    let (blur, passes) = if level == 1 { (0.0, 2) } else { (0.8, level) };
    let acrylic = material.acrylic > 0.0;
    let mut program = builtin_background_material_program(crate::material::EffectiveMaterial {
        blur,
        blur_passes: passes,
        saturation: if acrylic { material.saturation } else { 1.0 },
        noise: if acrylic { material.noise } else { 0.0 },
        brightness: 1.0,
        contrast: 1.0,
        vibrancy: if acrylic { material.vibrancy } else { 0.0 },
        glass: 0.0,
        acrylic: material.acrylic,
        acrylic_tone: material.acrylic_tone,
    })
    .program;
    program.id = launchpad_blur_program_id(level).expect("valid Launchpad blur level");
    validate_effect_program(program).expect("built-in Launchpad blur must validate")
}

/// Dual Kawase depth of the builtin background material when the material
/// configuration does not override it.
pub const BUILTIN_MATERIAL_BLUR_PASSES: u8 = crate::material::DEFAULT_MATERIAL_BLUR_PASSES;

/// Blur sigma, in output pixels, produced per unit of Kawase radius at depth
/// one (measured: depth 2/3/4 at radius 4 give 11.0/22.6/45.5 px).
const KAWASE_SIGMA_PER_RADIUS_LEVEL: f32 = 0.71;
/// Radius at which the blur steps down to a shallower level. Deeper levels at
/// a small radius are smoother than shallow levels at a large one, so a level
/// only runs between this and half of it.
const KAWASE_LEVEL_SWITCH_RADIUS: f32 = 3.0;
/// Smallest radius before the five-tap downsample degenerates into visible
/// position-dependent sampling.
const KAWASE_MIN_RADIUS: f32 = 1.5;
/// Smallest radius of a one-level material. The single downsample stays free of
/// echoes this low, so the lightest blur is about one pixel and the surface
/// reads almost clear, like Apple's glass.
const KAWASE_ONE_LEVEL_MIN_RADIUS: f32 = 0.7;
/// Largest radius before taps skip texels and the kernel turns non-monotone.
const KAWASE_MAX_RADIUS: f32 = 4.0;

const fn min_radius_for(max_passes: u8) -> f32 {
    if max_passes <= 1 {
        KAWASE_ONE_LEVEL_MIN_RADIUS
    } else {
        KAWASE_MIN_RADIUS
    }
}

/// Blur sigma (output pixels) the builtin material reaches at `blur` with at
/// most `max_passes` levels. The slider spans, on a log scale, from a light
/// two-level blur to the full size `max_passes` can reach, so every depth
/// keeps the same light end and more passes only extend the heavy end.
pub fn builtin_material_blur_sigma(blur: f32, max_passes: u8) -> f32 {
    let max_passes = max_passes.max(1);
    let min_passes = max_passes.min(2);
    let level = |passes: u8| KAWASE_SIGMA_PER_RADIUS_LEVEL * f32::from(1u16 << passes);
    let lightest = level(min_passes) * min_radius_for(max_passes);
    let heaviest = level(max_passes) * KAWASE_MAX_RADIUS;
    lightest * (heaviest / lightest).powf(blur.clamp(0.0, 1.0))
}

/// Kawase depth and radius the builtin material uses at `blur` with at most
/// `max_passes` levels: the shallowest level whose radius stays at or below
/// [`KAWASE_LEVEL_SWITCH_RADIUS`] (the deepest level runs up to
/// [`KAWASE_MAX_RADIUS`]).
pub fn builtin_material_blur_depth(blur: f32, max_passes: u8) -> (u8, f32) {
    let max_passes = max_passes.max(1);
    let min_passes = max_passes.min(2);
    let sigma = builtin_material_blur_sigma(blur, max_passes);
    let level = |passes: u8| KAWASE_SIGMA_PER_RADIUS_LEVEL * f32::from(1u16 << passes);
    let passes = (min_passes..max_passes)
        .find(|&passes| sigma <= level(passes) * KAWASE_LEVEL_SWITCH_RADIUS + 1.0e-3)
        .unwrap_or(max_passes);
    let radius = (sigma / level(passes)).clamp(min_radius_for(max_passes), KAWASE_MAX_RADIUS);
    (passes, radius)
}

/// Share of the backdrop's lightness the full acrylic replaces with its tone.
/// What is left keeps large light and dark areas apart.
const ACRYLIC_LUMINOSITY_OPACITY: f32 = 0.85;
/// Opacity of the flat tone the full acrylic lays over the result.
const ACRYLIC_TINT_OPACITY: f32 = 0.15;

/// Adds the acrylic layers on top of `base`: a luminosity blend towards the
/// grey `tone`, then a tint of the same grey. Both are affine in the color, so
/// they fold into the material's one color matrix and cost no extra pass.
///
/// luminosity: y = x + L * (tone - luma(x)); tint: z = (1 - T) * y + T * tone
fn acrylic_color_matrix(base: ColorMatrixSpec, strength: f32, tone: f32) -> ColorMatrixSpec {
    if !(strength > 0.0) {
        return base;
    }
    const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
    let strength = strength.min(1.0);
    let luminosity = ACRYLIC_LUMINOSITY_OPACITY * strength;
    let tint = ACRYLIC_TINT_OPACITY * strength;
    let apply = |color: [f32; 3], constant: f32| {
        let luma = color[0] * LUMA[0] + color[1] * LUMA[1] + color[2] * LUMA[2];
        color.map(|channel| (channel - luminosity * luma) * (1.0 - tint) + constant)
    };
    let mut matrix = base.matrix;
    for column in matrix.chunks_exact_mut(4).take(3) {
        let color = apply([column[0], column[1], column[2]], 0.0);
        column[..3].copy_from_slice(&color);
    }
    let bias = apply(
        [base.bias[0], base.bias[1], base.bias[2]],
        tone * (luminosity * (1.0 - tint) + tint),
    );
    ColorMatrixSpec {
        matrix,
        bias: [bias[0], bias[1], bias[2], base.bias[3]],
    }
}

/// Construct the one canonical background material graph from the compositor's
/// semantic snapshot. Radius and stage details remain Typhon-owned renderer policy.
pub fn builtin_background_material_program(
    material: crate::material::EffectiveMaterial,
) -> ValidatedEffectProgram {
    builtin_background_material_program_with_passes(material, material.blur_passes)
}

/// The builtin material graph with an explicit maximum Kawase depth in place
/// of the material's own. Fixtures whose geometry is tuned to a particular
/// sampling footprint pin their depth this way.
pub fn builtin_background_material_program_with_passes(
    material: crate::material::EffectiveMaterial,
    max_passes: u8,
) -> ValidatedEffectProgram {
    let source = EffectNodeId::new(1).expect("builtin source node id is non-zero");
    let blur = EffectNodeId::new(2).expect("builtin blur node id is non-zero");
    let saturation = EffectNodeId::new(3).expect("builtin saturation node id is non-zero");
    let noise = EffectNodeId::new(4).expect("builtin noise node id is non-zero");
    // Renderer-specific depth and radius are deliberately derived here, behind
    // the Typhon material boundary. Public controls stay normalized and
    // renderer-neutral. The radius is in half-texel units (the Dual Kawase
    // half-pixel convention) and kept within 1.5..=4: larger offsets alias
    // into blocky grid artifacts, so blur size comes from depth instead.
    let (passes, radius) = builtin_material_blur_depth(material.blur, max_passes);
    // Vibrancy adds saturation on top of the material's own.
    let saturation_factor = material.saturation * (1.0 + material.vibrancy);
    let desaturation = 1.0 - saturation_factor;
    let red_luminance = 0.2126 * desaturation;
    let green_luminance = 0.7152 * desaturation;
    let blue_luminance = 0.0722 * desaturation;
    // Contrast pivots on mid grey and brightness scales the result, applied
    // to the blurred colors in the encoded space the blur runs in:
    // out = brightness * (contrast * (x - 0.5) + 0.5).
    let gain = material.brightness * material.contrast;
    let lift = material.brightness * 0.5 * (1.0 - material.contrast);
    let color_matrix = ColorMatrixSpec {
        matrix: [
            (red_luminance + saturation_factor) * gain,
            red_luminance * gain,
            red_luminance * gain,
            0.0,
            green_luminance * gain,
            (green_luminance + saturation_factor) * gain,
            green_luminance * gain,
            0.0,
            blue_luminance * gain,
            blue_luminance * gain,
            (blue_luminance + saturation_factor) * gain,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ],
        bias: [lift, lift, lift, 0.0],
    };
    let color_matrix = acrylic_color_matrix(color_matrix, material.acrylic, material.acrylic_tone);
    // Zero passes is a material without blur: the backdrop goes straight to the
    // color stage. The program then has no Kawase node, so it is never a shared
    // blur or a terminal fusion candidate.
    let mut nodes = vec![EffectNode::source(source, EffectSource::Backdrop)];
    let color_input = if max_passes == 0 {
        source
    } else {
        nodes.push(EffectNode::dual_kawase(
            blur,
            source,
            DualKawaseBlurSpec::new(radius, passes, 1.0)
                .expect("builtin blur specification must validate"),
        ));
        blur
    };
    nodes.push(
        EffectNode::color_matrix(saturation, color_input, color_matrix)
            .expect("builtin material saturation validates"),
    );
    nodes.push(EffectNode::noise(
        noise,
        saturation,
        NoiseSpec::new(NoiseKind::Hash, material.noise * 0.08)
            .expect("builtin material noise validates"),
    ));
    validate_effect_program(EffectProgram {
        id: builtin_background_blur_program_id(),
        nodes,
        output: noise,
        working_space: EffectWorkingSpace::LinearSrgb,
        alpha_mode: EffectAlphaMode::Opaque,
        outsets: EffectOutsets::ZERO,
        frame_demand: EffectFrameDemand::OnDamage,
        failure_policy: EffectFailurePolicy::Passthrough,
    })
    .expect("builtin background blur program must validate")
}

#[cfg(test)]
mod material_look_tests {
    use super::*;
    use crate::effects::EffectNodeKind;

    fn look_matrix(brightness: f32, contrast: f32, vibrancy: f32) -> ColorMatrixSpec {
        let program = builtin_background_material_program(crate::material::EffectiveMaterial {
            blur: 0.5,
            blur_passes: 2,
            saturation: 1.0,
            noise: 0.0,
            brightness,
            contrast,
            vibrancy,
            glass: 0.0,
            acrylic: 0.0,
            acrylic_tone: 0.0,
        });
        program
            .program
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectNodeKind::ColorMatrix(spec) => Some(*spec),
                _ => None,
            })
            .expect("builtin material has a color matrix")
    }

    #[test]
    fn neutral_look_leaves_the_blurred_colors_alone() {
        let spec = look_matrix(1.0, 1.0, 0.0);
        assert_eq!(spec.matrix[0], 1.0);
        assert_eq!(spec.matrix[5], 1.0);
        assert_eq!(spec.matrix[10], 1.0);
        assert_eq!(spec.bias, [0.0; 4]);
    }

    #[test]
    fn contrast_pivots_on_mid_grey_and_brightness_scales_it() {
        // Mid grey stays at brightness * 0.5 whatever the contrast is.
        let spec = look_matrix(1.5, 0.5, 0.0);
        let mid_grey = spec.matrix[0] * 0.5 + spec.bias[0];
        assert!((mid_grey - 0.75).abs() < 1e-6, "{mid_grey}");
        // Lower contrast pulls white down toward the pivot.
        let white = spec.matrix[0] + spec.bias[0];
        assert!(white < 1.5);
    }

    #[test]
    fn vibrancy_raises_the_saturation_of_the_blurred_colors() {
        let plain = look_matrix(1.0, 1.0, 0.0);
        let vivid = look_matrix(1.0, 1.0, 0.5);
        // Saturation above one pushes a channel past its own luminance weight.
        assert!(vivid.matrix[0] > plain.matrix[0]);
        assert!(vivid.matrix[1] < plain.matrix[1]);
    }

    #[test]
    fn acrylic_pulls_lightness_to_its_tone_and_keeps_the_hue() {
        let shade = |strength, color: [f32; 3]| {
            let spec = acrylic_color_matrix(look_matrix(1.0, 1.0, 0.0), strength, 0.2);
            [0, 1, 2].map(|row| {
                (0..3)
                    .map(|column| spec.matrix[column * 4 + row] * color[column])
                    .sum::<f32>()
                    + spec.bias[row]
            })
        };
        // The tone itself is a fixed point.
        for channel in shade(1.0, [0.2; 3]) {
            assert!((channel - 0.2).abs() < 1e-5, "{channel}");
        }
        // Black and white end up close to the tone and in order.
        let (black, white) = (shade(1.0, [0.0; 3])[0], shade(1.0, [1.0; 3])[0]);
        assert!(black < 0.2 && white > 0.2 && white - black < 0.15);
        // A red backdrop stays red.
        let red = shade(1.0, [0.8, 0.2, 0.2]);
        assert!(red[0] > red[1] + 0.4);
        // Half strength sits between the plain blur and the full acrylic.
        let half = shade(0.5, [1.0; 3])[0];
        assert!(half > white && half < 1.0);
        assert_eq!(shade(0.0, [0.7, 0.3, 0.1]), shade(-1.0, [0.7, 0.3, 0.1]));
    }

    #[test]
    fn zero_passes_builds_a_material_without_a_blur_node() {
        let material = |passes| crate::material::EffectiveMaterial {
            blur: 0.0,
            blur_passes: passes,
            saturation: 1.0,
            noise: 0.0,
            brightness: 1.0,
            contrast: 1.0,
            vibrancy: 0.0,
            glass: 0.0,
            acrylic: 0.0,
            acrylic_tone: 0.0,
        };
        let kinds = |passes| {
            builtin_background_material_program(material(passes))
                .program
                .nodes
                .iter()
                .map(|node| std::mem::discriminant(&node.kind))
                .collect::<Vec<_>>()
        };
        let blurred = builtin_background_material_program(material(1));
        assert!(
            blurred
                .program
                .nodes
                .iter()
                .any(|node| matches!(node.kind, EffectNodeKind::DualKawaseBlur(_)))
        );
        let clear = builtin_background_material_program(material(0));
        assert!(
            !clear
                .program
                .nodes
                .iter()
                .any(|node| matches!(node.kind, EffectNodeKind::DualKawaseBlur(_)))
        );
        assert!(clear.lowering.uses_backdrop);
        assert_eq!(kinds(0).len() + 1, kinds(1).len());
    }
}
