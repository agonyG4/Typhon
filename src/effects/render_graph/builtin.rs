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

pub(crate) fn launchpad_blur_program(level: u8) -> ValidatedEffectProgram {
    let mut program = builtin_background_material_program(crate::material::EffectiveMaterial {
        blur: 0.8,
        blur_passes: level,
        saturation: 1.0,
        noise: 0.0,
    })
    .program;
    program.id = launchpad_blur_program_id(level).expect("valid Launchpad blur level");
    validate_effect_program(program).expect("built-in Launchpad blur must validate")
}

/// Id of the fixed-depth Gaussian program for `level`. It sits below the
/// Launchpad Kawase ids, leaving room for more fixed-depth kinds.
pub fn gaussian_blur_program_id(level: u8) -> Option<EffectProgramId> {
    if !LAUNCHPAD_BLUR_LEVELS.contains(&level) {
        return None;
    }
    EffectProgramId::new(u64::MAX - 16 - u64::from(level))
}

/// Plain Gaussian blur whose standard deviation is the one the Kawase blur of
/// the same level reaches (blur 0.8 at `level` passes), so the two kinds are
/// interchangeable for a surface and differ only in how the blur looks.
pub fn gaussian_blur_program(level: u8) -> ValidatedEffectProgram {
    let sigma = builtin_material_blur_sigma(0.8, level);
    let source = EffectNodeId::new(1).expect("source node id is non-zero");
    let blur = EffectNodeId::new(2).expect("blur node id is non-zero");
    validate_effect_program(EffectProgram {
        id: gaussian_blur_program_id(level).expect("valid Gaussian blur level"),
        nodes: vec![
            EffectNode::source(source, EffectSource::Backdrop),
            EffectNode::gaussian(
                blur,
                source,
                crate::effects::GaussianBlurSpec::new(sigma)
                    .expect("fixed-depth Gaussian sigma validates"),
            ),
        ],
        output: blur,
        working_space: EffectWorkingSpace::LinearSrgb,
        alpha_mode: EffectAlphaMode::Opaque,
        outsets: EffectOutsets::ZERO,
        frame_demand: EffectFrameDemand::OnDamage,
        failure_policy: EffectFailurePolicy::Passthrough,
    })
    .expect("built-in Gaussian blur must validate")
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
/// Largest radius before taps skip texels and the kernel turns non-monotone.
const KAWASE_MAX_RADIUS: f32 = 4.0;

/// Blur sigma (output pixels) the builtin material reaches at `blur` with at
/// most `max_passes` levels. The slider spans, on a log scale, from a light
/// two-level blur to the full size `max_passes` can reach, so every depth
/// keeps the same light end and more passes only extend the heavy end.
pub fn builtin_material_blur_sigma(blur: f32, max_passes: u8) -> f32 {
    let max_passes = max_passes.max(1);
    let min_passes = max_passes.min(2);
    let level = |passes: u8| KAWASE_SIGMA_PER_RADIUS_LEVEL * f32::from(1u16 << passes);
    let lightest = level(min_passes) * KAWASE_MIN_RADIUS;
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
    let radius = (sigma / level(passes)).clamp(KAWASE_MIN_RADIUS, KAWASE_MAX_RADIUS);
    (passes, radius)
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
    let saturation_factor = material.saturation;
    let desaturation = 1.0 - saturation_factor;
    let red_luminance = 0.2126 * desaturation;
    let green_luminance = 0.7152 * desaturation;
    let blue_luminance = 0.0722 * desaturation;
    let color_matrix = ColorMatrixSpec {
        matrix: [
            red_luminance + saturation_factor,
            red_luminance,
            red_luminance,
            0.0,
            green_luminance,
            green_luminance + saturation_factor,
            green_luminance,
            0.0,
            blue_luminance,
            blue_luminance,
            blue_luminance + saturation_factor,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ],
        bias: [0.0; 4],
    };
    validate_effect_program(EffectProgram {
        id: builtin_background_blur_program_id(),
        nodes: vec![
            EffectNode::source(source, EffectSource::Backdrop),
            EffectNode::dual_kawase(
                blur,
                source,
                DualKawaseBlurSpec::new(radius, passes, 1.0)
                    .expect("builtin blur specification must validate"),
            ),
            EffectNode::color_matrix(saturation, blur, color_matrix)
                .expect("builtin material saturation validates"),
            EffectNode::noise(
                noise,
                saturation,
                NoiseSpec::new(NoiseKind::Hash, material.noise * 0.08)
                    .expect("builtin material noise validates"),
            ),
        ],
        output: noise,
        working_space: EffectWorkingSpace::LinearSrgb,
        alpha_mode: EffectAlphaMode::Opaque,
        outsets: EffectOutsets::ZERO,
        frame_demand: EffectFrameDemand::OnDamage,
        failure_policy: EffectFailurePolicy::Passthrough,
    })
    .expect("builtin background blur program must validate")
}
