use super::{EglDrawLayer, GlProgram, RendererResult};
use glow::HasContext;
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Adjustment {
    pub brightness: i16,
    pub contrast: i16,
    pub saturation: i16,
    pub hue: i16,
    pub gamma: i16,
    pub temperature: i16,
}
impl Default for Adjustment {
    fn default() -> Self {
        Self {
            brightness: 100,
            contrast: 100,
            saturation: 100,
            hue: 0,
            gamma: 100,
            temperature: 0,
        }
    }
}
impl Adjustment {
    pub fn valid(self) -> bool {
        (0..=200).contains(&self.brightness)
            && (0..=200).contains(&self.contrast)
            && (0..=200).contains(&self.saturation)
            && (-180..=180).contains(&self.hue)
            && (25..=300).contains(&self.gamma)
            && (-100..=100).contains(&self.temperature)
    }
    fn pack(self) -> u64 {
        if self == Self::default() {
            return 0;
        }
        [
            self.brightness,
            self.contrast,
            self.saturation,
            self.hue + 180,
            self.gamma,
            self.temperature + 100,
        ]
        .into_iter()
        .enumerate()
        .fold(1u64 << 60, |acc, (i, v)| acc | ((v as u64) << (i * 10)))
    }
    fn unpack(bits: u64) -> Self {
        if bits == 0 {
            return Self::default();
        }
        let v = |i: usize| ((bits >> (i * 10)) & 1023) as i16;
        Self {
            brightness: v(0),
            contrast: v(1),
            saturation: v(2),
            hue: v(3) - 180,
            gamma: v(4),
            temperature: v(5) - 100,
        }
    }
}
static COLOR: OnceLock<AtomicU64> = OnceLock::new();
fn color() -> &'static AtomicU64 {
    COLOR.get_or_init(|| {
        use std::io::Read;
        // Eclipse owns persistence. Read once on session startup, never
        // on a frame or on a slider update after initialization.
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config"))
            });
        let initial = config
            .and_then(|config| {
                let file =
                    std::fs::File::open(config.join("astrea/wallpapers/settings.json")).ok()?;
                let mut bytes = Vec::new();
                file.take(1024 * 1024).read_to_end(&mut bytes).ok()?;
                let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
                serde_json::from_value::<Adjustment>(json.get("activeColor")?.clone())
                    .ok()
                    .filter(|value| value.valid())
            })
            .unwrap_or_default();
        AtomicU64::new(initial.pack())
    })
}
pub(crate) fn enabled() -> bool {
    color().load(Ordering::Relaxed) != 0
}
pub(crate) fn current() -> Adjustment {
    Adjustment::unpack(color().load(Ordering::Acquire))
}
pub(crate) fn set(value: Adjustment) -> bool {
    debug_assert!(value.valid());
    let packed = value.pack();
    color().swap(packed, Ordering::AcqRel) != packed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Active {
    pub layer: EglDrawLayer,
    pub value: Adjustment,
}

// Lazily compiled only for non-neutral wallpaper draws. No intermediate
// textures, readbacks, or copies. Capture uses the same projection as replay.
#[derive(Default)]
pub(super) struct Programs {
    output: Option<Program>,
    capture: Option<Program>,
}
struct Program {
    handle: GlProgram,
    opacity: Option<glow::UniformLocation>,
    matrix: Option<glow::UniformLocation>,
    bias_gamma: Option<glow::UniformLocation>,
    size: Option<glow::UniformLocation>,
    domain: Option<glow::UniformLocation>,
    origin: Option<glow::UniformLocation>,
    uploaded: Option<Adjustment>,
}
const FRAGMENT: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_texture;
uniform float u_opacity;
uniform mat3 u_matrix;
uniform vec4 u_bias_gamma;
in vec2 v_uv;
out vec4 out_color;
void main() {
    vec4 color = texture(u_texture, v_uv);
    vec3 straight = color.a > 0.0 ? color.rgb / color.a : vec3(0.0);
    vec3 corrected = clamp(u_matrix * straight + u_bias_gamma.rgb, 0.0, 1.0);
    if (u_bias_gamma.a != 1.0) corrected = pow(corrected, vec3(u_bias_gamma.a));
    out_color = vec4(corrected * color.a, color.a) * clamp(u_opacity, 0.0, 1.0);
}
"#;
impl Adjustment {
    fn uniforms(self) -> ([f32; 9], [f32; 4]) {
        // YIQ hue rotation, Rec.709 saturation, then warmth and exposure.
        let sat = self.saturation as f32 / 100.;
        let brightness = self.brightness as f32 / 100.;
        let contrast = self.contrast as f32 / 100.;
        let warmth = self.temperature as f32 / 100. * 0.25;
        let gains = [1. + warmth, 1., 1. - warmth];
        let (sin, cos) = (self.hue as f32).to_radians().sin_cos();
        let mut matrix = [0.; 9];
        for col in 0..3 {
            let mut rgb = [0.; 3];
            rgb[col] = 1.;
            let y = rgb[0] * 0.299 + rgb[1] * 0.587 + rgb[2] * 0.114;
            let i = rgb[0] * 0.596 - rgb[1] * 0.274 - rgb[2] * 0.322;
            let q = rgb[0] * 0.211 - rgb[1] * 0.523 + rgb[2] * 0.312;
            let ir = i * cos - q * sin;
            let qr = i * sin + q * cos;
            let rgb = if self.hue == 0 {
                rgb
            } else {
                [
                    y + 0.956 * ir + 0.621 * qr,
                    y - 0.272 * ir - 0.647 * qr,
                    y - 1.106 * ir + 1.703 * qr,
                ]
            };
            let luma = rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722;
            for row in 0..3 {
                matrix[col * 3 + row] = (if sat == 1. {
                    rgb[row]
                } else {
                    luma + (rgb[row] - luma) * sat
                }) * brightness
                    * contrast
                    * gains[row];
            }
        }
        let bias = (1. - contrast) * 0.5;
        (matrix, [bias, bias, bias, 100. / self.gamma as f32])
    }
}
impl Programs {
    pub(super) fn draw(
        &mut self,
        gl: &glow::Context,
        active: Active,
        original: GlProgram,
        capture: bool,
        space: super::lifecycle::LifecycleRenderTargetSpace,
        opacity: f32,
        start: i32,
        count: i32,
    ) -> RendererResult<()> {
        let slot = if capture {
            &mut self.capture
        } else {
            &mut self.output
        };
        if slot.is_none() {
            let handle = super::program::create_program_from_sources(
                gl,
                if capture {
                    super::program::CAPTURE_VERTEX_SHADER
                } else {
                    super::program::EGL_VERTEX_SHADER
                },
                FRAGMENT,
            )?;
            let uniform = |name| unsafe { gl.get_uniform_location(handle, name) };
            *slot = Some(Program {
                handle,
                opacity: uniform("u_opacity"),
                matrix: uniform("u_matrix"),
                bias_gamma: uniform("u_bias_gamma"),
                size: uniform("u_capture_output_size"),
                domain: uniform("u_capture_domain"),
                origin: uniform("u_capture_origin_bottom_left"),
                uploaded: None,
            });
        }
        let p = slot.as_mut().unwrap();
        unsafe {
            gl.use_program(Some(p.handle));
            gl.uniform_1_f32(p.opacity.as_ref(), opacity);
            if p.uploaded != Some(active.value) {
                let (matrix, bias) = active.value.uniforms();
                gl.uniform_matrix_3_f32_slice(p.matrix.as_ref(), false, &matrix);
                gl.uniform_4_f32_slice(p.bias_gamma.as_ref(), &bias);
                p.uploaded = Some(active.value);
            }
            if capture {
                let size = space.output_size();
                let domain = match space {
                    super::lifecycle::LifecycleRenderTargetSpace::Capture {
                        capture_domain,
                        ..
                    } => capture_domain,
                    _ => super::damage::OutputRect::new(0, 0, size.0, size.1),
                };
                gl.uniform_2_f32(p.size.as_ref(), size.0 as f32, size.1 as f32);
                gl.uniform_4_f32(
                    p.domain.as_ref(),
                    domain.x as f32,
                    domain.y as f32,
                    domain.width as f32,
                    domain.height as f32,
                );
                gl.uniform_1_i32(
                    p.origin.as_ref(),
                    i32::from(
                        space.framebuffer_origin() == super::OutputFramebufferOrigin::BottomLeft,
                    ),
                );
            }
            gl.draw_arrays(glow::TRIANGLES, start, count);
            gl.use_program(Some(original));
        }
        Ok(())
    }
    pub(super) fn destroy(&mut self, gl: &glow::Context) {
        for program in [&mut self.output, &mut self.capture]
            .into_iter()
            .filter_map(Option::take)
        {
            unsafe {
                gl.delete_program(program.handle);
            }
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderProgram,
                None,
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_and_packing() {
        let neutral = Adjustment::default();
        assert_eq!(neutral.pack(), 0);
        let value = Adjustment {
            brightness: 0,
            contrast: 200,
            saturation: 0,
            hue: -180,
            gamma: 300,
            temperature: 100,
        };
        assert!(value.valid());
        assert_eq!(Adjustment::unpack(value.pack()), value);
        assert!(
            !Adjustment {
                gamma: 0,
                ..neutral
            }
            .valid()
        );
        let (matrix, bias) = neutral.uniforms();
        assert_eq!(matrix, [1., 0., 0., 0., 1., 0., 0., 0., 1.]);
        assert_eq!(bias, [0., 0., 0., 1.]);
    }
}
