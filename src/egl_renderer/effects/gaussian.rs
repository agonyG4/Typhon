//! Separable Gaussian backdrop blur.
//!
//! A Gaussian node compiles to `levels` 2x2 reductions, one horizontal kernel
//! pass over the reduced texture, and one vertical kernel pass that writes the
//! full-size result. The kernel is a dense discrete Gaussian evaluated with
//! paired bilinear taps: every texel inside three sigma has a non-zero weight,
//! unlike the sparse rings of Kawase-style blurs, so wide blurs stay smooth and
//! free of the grid artifacts the Kawase offset limit exists to avoid.
//!
//! The programs share the Dual Kawase vertex shader and its uniform names
//! (`u_effect_texel_size`, `u_effect_blur_radius`), so the draw primitive that
//! owns target flip, damage scissors and state restore is reused unchanged;
//! `u_effect_blur_radius` carries the kernel sigma in input texels.

/// Variant of the Gaussian module a pass runs. The variant is part of the
/// shader program key, so the axis and the colour decode cost no per-draw
/// branching.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GaussianVariant {
    ReduceLinear = 0,
    ReduceSrgb = 1,
    HorizontalLinear = 2,
    HorizontalSrgb = 3,
    Vertical = 4,
}

/// Programs a Gaussian node can need. They are compiled on first use rather
/// than prewarmed: a session that never selects Gaussian pays nothing for them.
pub(crate) const GAUSSIAN_PROGRAM_COUNT: usize = 5;

impl GaussianVariant {
    pub(crate) const ALL: [Self; GAUSSIAN_PROGRAM_COUNT] = [
        Self::ReduceLinear,
        Self::ReduceSrgb,
        Self::HorizontalLinear,
        Self::HorizontalSrgb,
        Self::Vertical,
    ];

    pub(crate) const fn key(self) -> u64 {
        self as u64
    }

    pub(crate) const fn fragment(self) -> &'static str {
        match self {
            Self::ReduceLinear => GAUSSIAN_REDUCE_LINEAR_SHADER,
            Self::ReduceSrgb => GAUSSIAN_REDUCE_SRGB_SHADER,
            Self::HorizontalLinear => GAUSSIAN_HORIZONTAL_LINEAR_SHADER,
            Self::HorizontalSrgb => GAUSSIAN_HORIZONTAL_SRGB_SHADER,
            Self::Vertical => GAUSSIAN_VERTICAL_SHADER,
        }
    }

    pub(crate) fn from_key(key: u64) -> Option<Self> {
        Self::ALL.into_iter().find(|variant| variant.key() == key)
    }
}

// The body is a macro so `concat!` can splice it behind each variant's defines.
// GAUSSIAN_MODE: 0 reduce, 1 horizontal, 2 vertical. GAUSSIAN_DECODE: 1 when the
// input still holds premultiplied sRGB (the first pass of the chain only).
macro_rules! gaussian_fragment_body {
    () => {
        r#"
precision highp float;
precision highp int;
uniform sampler2D u_effect_input;
uniform vec2 u_effect_texel_size;
uniform float u_effect_blur_radius;
uniform int u_effect_input_flip_y;
in vec2 v_uv;
out vec4 out_color;

vec2 gaussian_sample_uv(vec2 logical_uv) {
    return u_effect_input_flip_y != 0
        ? vec2(logical_uv.x, 1.0 - logical_uv.y)
        : logical_uv;
}

#if GAUSSIAN_DECODE
vec4 gaussian_fetch(vec2 uv) {
    vec4 value = texture(u_effect_input, uv);
    if (any(isnan(value)) || any(isinf(value))) return vec4(0.0);
    value.a = clamp(value.a, 0.0, 1.0);
    value.rgb = clamp(value.rgb, vec3(0.0), vec3(value.a));
    if (value.a <= 0.00001) return vec4(0.0);
    vec3 straight = clamp(value.rgb / value.a, vec3(0.0), vec3(1.0));
    vec3 linear = vec3(
        straight.r <= 0.04045 ? straight.r / 12.92 : pow((straight.r + 0.055) / 1.055, 2.4),
        straight.g <= 0.04045 ? straight.g / 12.92 : pow((straight.g + 0.055) / 1.055, 2.4),
        straight.b <= 0.04045 ? straight.b / 12.92 : pow((straight.b + 0.055) / 1.055, 2.4)
    );
    return vec4(clamp(linear * value.a, vec3(0.0), vec3(value.a)), value.a);
}
#else
vec4 gaussian_fetch(vec2 uv) {
    return texture(u_effect_input, uv);
}
#endif

void main() {
    vec2 uv = gaussian_sample_uv(v_uv);
#if GAUSSIAN_MODE == 0
    // 2x2 box reduction. The output texel centre sits on the corner shared by
    // four input texels, so one bilinear fetch is their exact average; an sRGB
    // input is decoded per texel first.
#if GAUSSIAN_DECODE
    vec2 half_texel = u_effect_texel_size * 0.5;
    out_color = 0.25 * (
        gaussian_fetch(uv + vec2(half_texel.x, half_texel.y)) +
        gaussian_fetch(uv + vec2(-half_texel.x, half_texel.y)) +
        gaussian_fetch(uv + vec2(half_texel.x, -half_texel.y)) +
        gaussian_fetch(uv + vec2(-half_texel.x, -half_texel.y)));
#else
    out_color = gaussian_fetch(uv);
#endif
#else
#if GAUSSIAN_MODE == 1
    vec2 step_uv = vec2(u_effect_texel_size.x, 0.0);
#else
    vec2 step_uv = vec2(0.0, u_effect_texel_size.y);
#endif
    float sigma = max(u_effect_blur_radius, 0.001);
    float support = min(16.0, ceil(3.0 * sigma));
    float inv_variance = 0.5 / (sigma * sigma);
    vec4 sum = gaussian_fetch(uv);
    float total = 1.0;
#if GAUSSIAN_DECODE
    // Decoding must see each texel, so no bilinear pairing here. This variant
    // runs only for a blur narrow enough to need no reduction.
    for (int i = 1; i <= 16; ++i) {
        float a = float(i);
        if (a > support) break;
        float weight = exp(-a * a * inv_variance);
        sum += (gaussian_fetch(uv + step_uv * a) + gaussian_fetch(uv - step_uv * a)) * weight;
        total += 2.0 * weight;
    }
#else
    // Dense discrete Gaussian, paired through the bilinear filter: a fetch
    // between texels a and a + 1 returns their weighted mean, so two taps do
    // the work of four.
    for (int i = 0; i < 8; ++i) {
        float a = float(2 * i + 1);
        if (a > support) break;
        float b = a + 1.0;
        float wa = exp(-a * a * inv_variance);
        float wb = b <= support ? exp(-b * b * inv_variance) : 0.0;
        float weight = wa + wb;
        vec2 offset = step_uv * ((a * wa + b * wb) / weight);
        sum += (gaussian_fetch(uv + offset) + gaussian_fetch(uv - offset)) * weight;
        total += 2.0 * weight;
    }
#endif
    out_color = sum / total;
#endif
}
"#
    };
}

pub(crate) const GAUSSIAN_REDUCE_LINEAR_SHADER: &str = concat!(
    "#version 300 es\n#define GAUSSIAN_MODE 0\n#define GAUSSIAN_DECODE 0\n",
    gaussian_fragment_body!()
);
pub(crate) const GAUSSIAN_REDUCE_SRGB_SHADER: &str = concat!(
    "#version 300 es\n#define GAUSSIAN_MODE 0\n#define GAUSSIAN_DECODE 1\n",
    gaussian_fragment_body!()
);
pub(crate) const GAUSSIAN_HORIZONTAL_LINEAR_SHADER: &str = concat!(
    "#version 300 es\n#define GAUSSIAN_MODE 1\n#define GAUSSIAN_DECODE 0\n",
    gaussian_fragment_body!()
);
pub(crate) const GAUSSIAN_HORIZONTAL_SRGB_SHADER: &str = concat!(
    "#version 300 es\n#define GAUSSIAN_MODE 1\n#define GAUSSIAN_DECODE 1\n",
    gaussian_fragment_body!()
);
// The vertical pass always reads the horizontal pass's linear output.
pub(crate) const GAUSSIAN_VERTICAL_SHADER: &str = concat!(
    "#version 300 es\n#define GAUSSIAN_MODE 2\n#define GAUSSIAN_DECODE 0\n",
    gaussian_fragment_body!()
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_have_distinct_stable_keys_and_round_trip() {
        let mut keys = GaussianVariant::ALL.map(GaussianVariant::key).to_vec();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), GAUSSIAN_PROGRAM_COUNT);
        for variant in GaussianVariant::ALL {
            assert_eq!(GaussianVariant::from_key(variant.key()), Some(variant));
        }
        assert_eq!(GaussianVariant::from_key(99), None);
    }

    #[test]
    fn every_variant_declares_the_uniforms_the_shared_draw_primitive_writes() {
        for variant in GaussianVariant::ALL {
            let source = variant.fragment();
            assert!(source.starts_with("#version 300 es\n"));
            for name in [
                "u_effect_input",
                "u_effect_texel_size",
                "u_effect_blur_radius",
                "u_effect_input_flip_y",
            ] {
                assert!(source.contains(name), "{variant:?} lacks {name}");
            }
        }
    }
}
