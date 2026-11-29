//! GPU-only conversion of raw normalized NV12/P010 plane textures into an
//! RGB render target. Kept out of live DMA-BUF feedback until the driver can
//! import both raw planes without implicit color conversion.
use super::RendererResult;
use glow::HasContext;
use oblivion_one::render_backend::{buffer::BufferSize, yuv::Yuv420Conversion};
use std::io;

use khronos_egl as egl;
use oblivion_one::render_backend::{
    buffer::DmabufBufferHandle,
    egl_gles::{EGL_LINUX_DMA_BUF_EXT, EglGlesDmabufImportAttributes},
};

/// A successful import holds the two EGL image views and their texture views.
/// It deliberately never reinterprets tiled or implicit modifiers as linear.
/// The caller must retain the source buffer and settle its acquire/release
/// synchronization around conversion.
pub(super) struct ImportedYuvPlanes<'a> {
    y: ImportedYuvPlane<'a>,
    uv: ImportedYuvPlane<'a>,
}

struct ImportedYuvPlane<'a> {
    gl: &'a glow::Context,
    egl: &'a super::EglInstance,
    display: egl::Display,
    image: egl::Image,
    texture: glow::Texture,
}

impl<'a> ImportedYuvPlanes<'a> {
    pub(super) fn import(
        gl: &'a glow::Context,
        egl: &'a super::EglInstance,
        display: egl::Display,
        handle: &DmabufBufferHandle,
    ) -> RendererResult<Self> {
        let target = super::load_egl_image_target_texture_2d(egl)
            .ok_or_else(|| io::Error::other("GL_OES_EGL_image unavailable"))?;
        // Validate both descriptions before allocating any GPU objects.
        let y_attrs = EglGlesDmabufImportAttributes::from_linear_yuv_plane(handle, 0)
            .map_err(|err| io::Error::other(format!("invalid Y plane: {err:?}")))?;
        let uv_attrs = EglGlesDmabufImportAttributes::from_linear_yuv_plane(handle, 1)
            .map_err(|err| io::Error::other(format!("invalid UV plane: {err:?}")))?;
        let y = ImportedYuvPlane::import(gl, egl, display, target, &y_attrs)?;
        let uv = ImportedYuvPlane::import(gl, egl, display, target, &uv_attrs)?;
        Ok(Self { y, uv })
    }

    pub(super) fn textures(&self) -> (glow::Texture, glow::Texture) {
        (self.y.texture, self.uv.texture)
    }
}

impl<'a> ImportedYuvPlane<'a> {
    fn import(
        gl: &'a glow::Context,
        egl: &'a super::EglInstance,
        display: egl::Display,
        target: super::GlEglImageTargetTexture2DOes,
        attrs: &EglGlesDmabufImportAttributes,
    ) -> RendererResult<Self> {
        // A failed second plane import must unwind the first one.
        let image = egl.create_image(
            display,
            unsafe { egl::Context::from_ptr(egl::NO_CONTEXT) },
            EGL_LINUX_DMA_BUF_EXT,
            unsafe { egl::ClientBuffer::from_ptr(std::ptr::null_mut()) },
            attrs.as_slice(),
        )?;
        let guard = super::EglImageGuard::new(image, |image| {
            let _ = egl.destroy_image(display, image);
        });
        unsafe {
            let texture = gl.create_texture().map_err(io::Error::other)?;
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::ImportedGlTextureView,
                None,
            );
            let previous = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::NEAREST as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            target(glow::TEXTURE_2D, guard.image().as_ptr());
            let error = gl.get_error();
            gl.bind_texture(glow::TEXTURE_2D, previous);
            if error != glow::NO_ERROR {
                gl.delete_texture(texture);
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::ImportedGlTextureView,
                    None,
                );
                return Err(io::Error::other(format!(
                    "raw YUV plane texture import failed: {error:#x}"
                ))
                .into());
            }
            Ok(Self {
                gl,
                egl,
                display,
                image: guard.disarm(),
                texture,
            })
        }
    }
}

impl Drop for ImportedYuvPlane<'_> {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_texture(self.texture);
        }
        let _ = self.egl.destroy_image(self.display, self.image);
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ImportedGlTextureView,
            None,
        );
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ImportedEglImageView,
            None,
        );
    }
}

const VERTEX: &str = r#"#version 300 es
void main() {
    vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const FRAGMENT: &str = r#"#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D u_y;
uniform highp sampler2D u_uv;
uniform float u_sample_to_code;
uniform vec4 u_range; // y offset/scale, chroma offset/scale
uniform vec2 u_kr_kb;
uniform vec2 u_chroma_position;
out vec4 color;

vec2 chroma_at(ivec2 p) {
    ivec2 limit = textureSize(u_uv, 0) - ivec2(1);
    return texelFetch(u_uv, clamp(p, ivec2(0), limit), 0).rg;
}

void main() {
    ivec2 pixel = ivec2(gl_FragCoord.xy);
    float y = (texelFetch(u_y, pixel, 0).r * u_sample_to_code - u_range.x) * u_range.y;
    // Interpolate in chroma sample-index space. The input pixel center is
    // at integer index zero; offset is in luma-pixel units (H.273).
    vec2 q = (vec2(pixel) - u_chroma_position) * 0.5;
    ivec2 base = ivec2(floor(q));
    vec2 f = fract(q);
    vec2 uv = mix(mix(chroma_at(base), chroma_at(base + ivec2(1, 0)), f.x),
                  mix(chroma_at(base + ivec2(0, 1)), chroma_at(base + ivec2(1, 1)), f.x), f.y);
    vec2 cbcr = (uv * u_sample_to_code - vec2(u_range.z)) * u_range.w;
    float kr = u_kr_kb.x;
    float kb = u_kr_kb.y;
    float r = y + 2.0 * (1.0 - kr) * cbcr.y;
    float b = y + 2.0 * (1.0 - kb) * cbcr.x;
    float g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    color = vec4(clamp(vec3(r, g, b), 0.0, 1.0), 1.0);
}
"#;

const DISABLED: [u32; 7] = [
    glow::BLEND,
    glow::SCISSOR_TEST,
    glow::DEPTH_TEST,
    glow::STENCIL_TEST,
    glow::CULL_FACE,
    glow::RASTERIZER_DISCARD,
    glow::DITHER,
];

/// One program per render context. No allocation or readback per draw.
/// The destination must be a complete, non-aliasing framebuffer whose
/// extent matches the luma texture. Both plane textures must be complete
/// normalized R8/RG8 or R16/RG16 textures with matching dimensions.
pub(super) struct PlanarYuvConverter<'a> {
    gl: &'a glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    y: Option<glow::UniformLocation>,
    uv: Option<glow::UniformLocation>,
    sample_to_code: Option<glow::UniformLocation>,
    range: Option<glow::UniformLocation>,
    kr_kb: Option<glow::UniformLocation>,
    chroma_position: Option<glow::UniformLocation>,
}

impl<'a> PlanarYuvConverter<'a> {
    pub(super) fn new(gl: &'a glow::Context) -> RendererResult<Self> {
        let program = super::program::create_program_from_sources(gl, VERTEX, FRAGMENT)?;
        unsafe {
            let vao = match gl.create_vertex_array() {
                Ok(vao) => vao,
                Err(error) => {
                    gl.delete_program(program);
                    crate::gpu_residency::record_gpu_resource_retirement(
                        crate::gpu_residency::GpuResourceClass::ShaderProgram,
                        None,
                    );
                    return Err(io::Error::other(error).into());
                }
            };
            Ok(Self {
                gl,
                program,
                vao,
                y: gl.get_uniform_location(program, "u_y"),
                uv: gl.get_uniform_location(program, "u_uv"),
                sample_to_code: gl.get_uniform_location(program, "u_sample_to_code"),
                range: gl.get_uniform_location(program, "u_range"),
                kr_kb: gl.get_uniform_location(program, "u_kr_kb"),
                chroma_position: gl.get_uniform_location(program, "u_chroma_position"),
            })
        }
    }

    pub(super) fn convert(
        &self,
        y: glow::Texture,
        uv: glow::Texture,
        destination: glow::Framebuffer,
        size: BufferSize,
        conversion: Yuv420Conversion,
    ) -> RendererResult<()> {
        let width = i32::try_from(size.width)?;
        let height = i32::try_from(size.height)?;
        if width <= 0 || height <= 0 || y == uv {
            return Err(io::Error::other("invalid YUV plane geometry").into());
        }
        let gl = self.gl;
        let uniforms = conversion.uniforms();
        unsafe {
            let old_fbo = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            let old_program = gl.get_parameter_program(glow::CURRENT_PROGRAM);
            let old_vao = gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING);
            let old_active = gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32;
            let mut old_viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut old_viewport);
            let old_mask = gl.get_parameter_bool_array::<4>(glow::COLOR_WRITEMASK);
            let old_enabled = DISABLED.map(|cap| gl.is_enabled(cap));
            gl.active_texture(glow::TEXTURE0);
            let old_y = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            gl.active_texture(glow::TEXTURE1);
            let old_uv = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);

            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(destination));
            let status = gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER);
            let result = if status != glow::FRAMEBUFFER_COMPLETE {
                Err(io::Error::other(format!(
                    "YUV framebuffer incomplete: {status:#x}"
                )))
            } else {
                for cap in DISABLED {
                    gl.disable(cap);
                }
                gl.color_mask(true, true, true, true);
                gl.viewport(0, 0, width, height);
                gl.use_program(Some(self.program));
                gl.bind_vertex_array(Some(self.vao));
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(y));
                gl.active_texture(glow::TEXTURE1);
                gl.bind_texture(glow::TEXTURE_2D, Some(uv));
                gl.uniform_1_i32(self.y.as_ref(), 0);
                gl.uniform_1_i32(self.uv.as_ref(), 1);
                gl.uniform_1_f32(self.sample_to_code.as_ref(), uniforms.sample_to_code);
                gl.uniform_4_f32(
                    self.range.as_ref(),
                    uniforms.y_offset,
                    uniforms.y_scale,
                    uniforms.chroma_offset,
                    uniforms.chroma_scale,
                );
                gl.uniform_2_f32(self.kr_kb.as_ref(), uniforms.kr_kb[0], uniforms.kr_kb[1]);
                gl.uniform_2_f32(
                    self.chroma_position.as_ref(),
                    uniforms.chroma_position[0],
                    uniforms.chroma_position[1],
                );
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                let error = gl.get_error();
                if error == glow::NO_ERROR {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "YUV conversion GL error {error:#x}"
                    )))
                }
            };
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, old_fbo);
            gl.use_program(old_program);
            gl.bind_vertex_array(old_vao);
            gl.viewport(
                old_viewport[0],
                old_viewport[1],
                old_viewport[2],
                old_viewport[3],
            );
            gl.color_mask(old_mask[0], old_mask[1], old_mask[2], old_mask[3]);
            for (cap, enabled) in DISABLED.into_iter().zip(old_enabled) {
                if enabled {
                    gl.enable(cap);
                } else {
                    gl.disable(cap);
                }
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, old_y);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, old_uv);
            gl.active_texture(old_active);
            result.map_err(Into::into)
        }
    }
}

impl Drop for PlanarYuvConverter<'_> {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_program(self.program);
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ShaderProgram,
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::render_backend::{
        egl_gles::{EglYuvMatrix, EglYuvRange},
        yuv::{Chroma420Location, Yuv420Format},
    };

    unsafe fn texture(
        gl: &glow::Context,
        size: BufferSize,
        storage: u32,
        channels: u32,
        ty: u32,
        pixels: Option<&[u8]>,
    ) -> glow::Texture {
        unsafe {
            let t = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::NEAREST as i32,
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                storage as i32,
                size.width as i32,
                size.height as i32,
                0,
                channels,
                ty,
                glow::PixelUnpackData::Slice(pixels),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
            t
        }
    }

    #[test]
    fn yuv420_gpu_conversion_handles_nv12_and_p010_range_matrix_and_chroma() {
        let harness = super::super::tests::GlesEffectTestHarness::new(4, 4);
        let gl = &harness.gl;
        let converter = PlanarYuvConverter::new(gl).unwrap();
        let size = BufferSize::new(4, 4).unwrap();
        let chroma = BufferSize::new(2, 2).unwrap();
        unsafe {
            let dest = texture(gl, size, glow::RGBA8, glow::RGBA, glow::UNSIGNED_BYTE, None);
            let fbo = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(dest),
                0,
            );
            assert_eq!(
                gl.check_framebuffer_status(glow::FRAMEBUFFER),
                glow::FRAMEBUFFER_COMPLETE
            );
            for format in [Yuv420Format::Nv12, Yuv420Format::P010] {
                let (y, uv) = match format {
                    Yuv420Format::Nv12 => (
                        texture(
                            gl,
                            size,
                            glow::R8,
                            glow::RED,
                            glow::UNSIGNED_BYTE,
                            Some(&[16; 16]),
                        ),
                        texture(
                            gl,
                            chroma,
                            glow::RG8,
                            glow::RG,
                            glow::UNSIGNED_BYTE,
                            Some(&[128; 8]),
                        ),
                    ),
                    Yuv420Format::P010 => {
                        let ys = [64u16 << 6; 16];
                        let cs = [512u16 << 6; 8];
                        (
                            texture(
                                gl,
                                size,
                                glow::R16,
                                glow::RED,
                                glow::UNSIGNED_SHORT,
                                Some(bytemuck::cast_slice(&ys)),
                            ),
                            texture(
                                gl,
                                chroma,
                                glow::RG16,
                                glow::RG,
                                glow::UNSIGNED_SHORT,
                                Some(bytemuck::cast_slice(&cs)),
                            ),
                        )
                    }
                };
                for matrix in [
                    EglYuvMatrix::Bt601,
                    EglYuvMatrix::Bt709,
                    EglYuvMatrix::Bt2020,
                ] {
                    for range in [EglYuvRange::Limited, EglYuvRange::Full] {
                        converter
                            .convert(
                                y,
                                uv,
                                fbo,
                                size,
                                Yuv420Conversion {
                                    format,
                                    matrix,
                                    range,
                                    chroma_location: Chroma420Location::Type5,
                                },
                            )
                            .unwrap();
                        let mut pixels = [0u8; 64];
                        gl.read_pixels(
                            0,
                            0,
                            4,
                            4,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelPackData::Slice(Some(&mut pixels)),
                        );
                        let expected = if range == EglYuvRange::Limited { 0 } else { 16 };
                        for p in pixels.chunks_exact(4) {
                            for value in &p[..3] {
                                assert!(
                                    (i32::from(*value) - expected).abs() <= 1,
                                    "{format:?} {matrix:?} {range:?} {p:?}"
                                );
                            }
                            assert_eq!(p[3], 255);
                        }
                    }
                }
                gl.delete_texture(y);
                gl.delete_texture(uv);
            }

            // Non-neutral Cb/Cr and vertically changing samples ensure the
            // matrix and chroma location affect actual rendered pixels.
            let y = texture(
                gl,
                size,
                glow::R8,
                glow::RED,
                glow::UNSIGNED_BYTE,
                Some(&[81; 16]),
            );
            let uv = texture(
                gl,
                chroma,
                glow::RG8,
                glow::RG,
                glow::UNSIGNED_BYTE,
                Some(&[90, 240, 90, 240, 240, 90, 240, 90]),
            );
            let mut previous = None;
            for location in [Chroma420Location::Type2, Chroma420Location::Type4] {
                converter
                    .convert(
                        y,
                        uv,
                        fbo,
                        size,
                        Yuv420Conversion {
                            format: Yuv420Format::Nv12,
                            matrix: EglYuvMatrix::Bt601,
                            range: EglYuvRange::Limited,
                            chroma_location: location,
                        },
                    )
                    .unwrap();
                let mut pixels = [0u8; 64];
                gl.read_pixels(
                    0,
                    0,
                    4,
                    4,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut pixels)),
                );
                assert!(pixels[0] >= 250 && pixels[1] <= 2 && pixels[2] <= 2);
                if let Some(prior) = previous {
                    assert_ne!(prior, pixels);
                }
                previous = Some(pixels);
            }
            gl.delete_texture(y);
            gl.delete_texture(uv);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fbo);
            gl.delete_texture(dest);
        }
    }
}
