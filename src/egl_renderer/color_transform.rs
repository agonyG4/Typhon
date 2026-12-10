//! Normalized SDR RGB transform for the internal surface prepass.
//! Explicit premultiplied alpha, no implicit gamut mapping or PQ. Client color protocol
//! admission is deliberately not enabled.
use oblivion_one::native::kms::color_transform::{RgbTransform, Transfer};

#[derive(Clone, Copy, Debug)]
pub(super) struct GlesRgbTransform {
    pub decode: i32,
    pub encode: i32,
    pub rows: [[f32; 3]; 3],
    pub identity: bool,
}
impl GlesRgbTransform {
    pub(super) fn new(reference: &RgbTransform) -> Option<Self> {
        fn transfer(t: Transfer) -> Option<i32> {
            match t {
                Transfer::Linear => Some(0),
                Transfer::Srgb => Some(1),
                Transfer::Gamma22 => Some(2),
                Transfer::Pq => None,
            }
        }
        if !reference.cube_in_range() {
            return None;
        }
        Some(Self {
            decode: transfer(reference.source_encoding().transfer)?,
            encode: transfer(reference.destination_encoding().transfer)?,
            rows: reference.linear_matrix().map(|r| r.map(|v| v as f32)),
            identity: reference.is_identity(),
        })
    }
}

// Shared GLSL function for qualification and the surface texture prepass.
// Identity returns the original encoded values, avoiding a lossy roundtrip.
pub(super) const OPAQUE_RGB_GLSL: &str = r#"
uniform highp int u_decode;
uniform highp int u_encode;
uniform highp int u_identity;
uniform highp vec3 u_row0;
uniform highp vec3 u_row1;
uniform highp vec3 u_row2;
highp float color_decode(highp float v) {
    if (u_decode == 1) return v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4);
    if (u_decode == 2) return pow(v, 2.2);
    return v;
}
highp float color_encode(highp float v) {
    if (u_encode == 1) return v <= 0.0031308 ? v * 12.92 : 1.055 * pow(v, 1.0 / 2.4) - 0.055;
    if (u_encode == 2) return pow(v, 1.0 / 2.2);
    return v;
}
highp vec3 typhon_opaque_rgb_transform(highp vec3 rgb) {
    if (u_identity != 0) return rgb;
    highp vec3 linear = vec3(color_decode(rgb.r), color_decode(rgb.g), color_decode(rgb.b));
    // Cube-in-range admission precedes shader construction. Absorb float
    // rounding at the endpoints only, not arbitrary gamut mapping.
    highp vec3 dst = clamp(vec3(dot(u_row0,linear), dot(u_row1,linear), dot(u_row2,linear)),0.0,1.0);
    return clamp(vec3(color_encode(dst.r),color_encode(dst.g),color_encode(dst.b)),0.0,1.0);
}
// Wayland ARGB stores premultiplied encoded color. Transform straight
// components, then restore premultiplication in the destination encoding.
highp vec4 typhon_premultiplied_rgb_transform(highp vec4 rgba) {
    if (rgba.a <= 0.0) return vec4(0.0);
    if (u_identity != 0) return rgba;
    highp vec3 straight_rgb = clamp(rgba.rgb / rgba.a, 0.0, 1.0);
    return vec4(typhon_opaque_rgb_transform(straight_rgb) * rgba.a, rgba.a);
}

"#;
