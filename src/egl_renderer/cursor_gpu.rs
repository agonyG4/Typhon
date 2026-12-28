//! GPU-only cursor normalization on the owning EGL context.
//! This primitive is not yet used by the cursor presentation path. Its
//! caller must retain both DMA-BUFs and their physical-use guards until the
//! returned completion fence signals, including on KMS cancellation.
use super::{
    EglInstance, GlEglImageTargetTexture2DOes,
    native_fence::{NativeFenceFunctions, NativeRenderFence},
    screencopy_blit::DmabufRenderTarget,
};
use glow::HasContext;
use khronos_egl as egl;
use oblivion_one::{
    compositor::{RenderableSurface, SurfaceBufferMapping, SurfaceGeometryRect, SurfaceUvQuad},
    cursor_geometry::{CursorGeometry, CursorHotspot, CursorSize, geometry_for_surface},
    render_backend::buffer::{BufferSize, DmabufBufferHandle, DrmFormat, DrmModifier},
};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
};
use wayland_server::protocol::wl_output::Transform;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CursorGpuPlan {
    source: CursorSize,
    pub(crate) geometry: CursorGeometry,
    blit_axes: Option<(bool, bool)>,
    uv: SurfaceUvQuad,
    alpha: u32,
}

impl CursorGpuPlan {
    pub(crate) fn for_surface(
        surface: &RenderableSurface,
        hotspot: (i32, i32),
        output_scale: f64,
        output_transform: u32,
        limit: (u32, u32),
    ) -> io::Result<Self> {
        if !surface.buffer.rgb_transfer().is_identity() {
            return Err(io::Error::other("cursor color conversion not qualified"));
        }
        let buffer = surface
            .dmabuf_handle()
            .ok_or_else(|| io::Error::other("cursor has no DMA-BUF"))?;
        if output_transform != 0 {
            return Err(io::Error::other("transformed output cursor not qualified"));
        }
        let size = buffer.size();
        let plan = Self::with_viewport(
            CursorSize::new(size.width, size.height),
            surface.buffer_scale,
            surface.buffer_transform,
            CursorHotspot::new(hotspot.0, hotspot.1),
            output_scale,
            limit,
            surface
                .viewport_source
                .map(|r| SurfaceGeometryRect::new(r.x, r.y, r.width, r.height)),
            surface.viewport_destination,
            surface.alpha_multiplier,
        )?;
        if plan.geometry.logical_size != CursorSize::new(surface.width, surface.height) {
            return Err(io::Error::other("cursor surface geometry changed"));
        }
        plan.validate_source(buffer)?;
        Ok(plan)
    }

    #[cfg(test)]
    pub(crate) fn new(
        source: CursorSize,
        scale: u32,
        transform: Transform,
        hotspot: CursorHotspot,
        output_scale: f64,
        limit: (u32, u32),
    ) -> io::Result<Self> {
        Self::with_viewport(
            source,
            scale,
            transform,
            hotspot,
            output_scale,
            limit,
            None,
            None,
            u32::MAX,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_viewport(
        source: CursorSize,
        scale: u32,
        transform: Transform,
        hotspot: CursorHotspot,
        output_scale: f64,
        limit: (u32, u32),
        crop: Option<SurfaceGeometryRect>,
        destination: Option<BufferSize>,
        alpha: u32,
    ) -> io::Result<Self> {
        if !output_scale.is_finite()
            || output_scale <= 0.0
            || source.width > 4096
            || source.height > 4096
        {
            return Err(io::Error::other("cursor source or scale out of range"));
        }
        let raw = BufferSize::new(source.width, source.height)
            .ok_or_else(|| io::Error::other("empty cursor"))?;
        let mapping = SurfaceBufferMapping::new(raw, scale, transform, crop, destination)
            .map_err(|err| io::Error::other(format!("invalid cursor mapping: {err:?}")))?;
        let extent = mapping.surface_extent();
        let geometry = geometry_for_surface(
            source,
            scale,
            transform,
            Some(CursorSize::new(extent.width, extent.height)),
            hotspot,
            output_scale,
        )
        .map_err(io::Error::other)?;
        if geometry.physical_size.width > limit.0
            || geometry.physical_size.height > limit.1
            || geometry.physical_size.width > i32::MAX as u32
            || geometry.physical_size.height > i32::MAX as u32
            || geometry.physical_hotspot.x < 0
            || geometry.physical_hotspot.y < 0
            || geometry.physical_hotspot.x as u32 >= geometry.physical_size.width
            || geometry.physical_hotspot.y as u32 >= geometry.physical_size.height
        {
            return Err(io::Error::other(
                "cursor destination or hotspot exceeds plane extent",
            ));
        }
        let uv = mapping
            .source_uv_quad()
            .ok_or_else(|| io::Error::other("invalid cursor UV mapping"))?;
        let blit_axes = if crop.is_none() && destination.is_none() && alpha == u32::MAX {
            match transform {
                Transform::Normal => Some((false, false)),
                Transform::_180 => Some((true, true)),
                Transform::Flipped => Some((true, false)),
                Transform::Flipped180 => Some((false, true)),
                _ => None,
            }
        } else {
            None
        };
        Ok(Self {
            source,
            geometry,
            blit_axes,
            uv,
            alpha,
        })
    }

    fn validate_source(self, buffer: &DmabufBufferHandle) -> io::Result<()> {
        let size = buffer.size();
        if buffer.planes().len() != 1
            || !matches!(
                buffer.format(),
                DrmFormat::Argb8888 | DrmFormat::Xrgb8888 | DrmFormat::Xbgr8888
            )
            || self.source != CursorSize::new(size.width, size.height)
        {
            return Err(io::Error::other(
                "cursor source is not a supported single-plane RGB image",
            ));
        }
        Ok(())
    }

    fn validate_destination(self, buffer: &DmabufBufferHandle, linear: bool) -> io::Result<()> {
        let size = buffer.size();
        let [plane] = buffer.planes() else {
            return Err(io::Error::other("cursor destination must have one plane"));
        };
        let descriptor = plane.descriptor();
        if buffer.format() != DrmFormat::Argb8888
            || descriptor.modifier == DrmModifier::INVALID
            || (linear && descriptor.modifier != DrmModifier::LINEAR)
            || descriptor.plane_index != 0
            || descriptor.offset % 4 != 0
            || descriptor.stride % 4 != 0
            || size
                .width
                .checked_mul(4)
                .is_none_or(|row| descriptor.stride < row)
            || self.geometry.physical_size != CursorSize::new(size.width, size.height)
        {
            return Err(io::Error::other(
                "cursor destination must be exact-size linear ARGB",
            ));
        }
        Ok(())
    }

    fn source_rect(self) -> Option<[i32; 4]> {
        let (flip_x, flip_y) = self.blit_axes?;
        let (w, h) = (self.source.width as i32, self.source.height as i32);
        let (x0, x1) = if flip_x { (w, 0) } else { (0, w) };
        let (y0, y1) = if flip_y { (h, 0) } else { (0, h) };
        Some([x0, y0, x1, y1])
    }

    /// Top-left scanout convention on both source and destination. Preserve
    /// read/draw bindings and scissor state; nearest filtering keeps pixels
    /// crisp. GL performs format conversion, not a CPU swizzle.
    pub(crate) fn blit(
        self,
        gl: &glow::Context,
        source: glow::Framebuffer,
        destination: glow::Framebuffer,
    ) -> io::Result<()> {
        if source == destination {
            return Err(io::Error::other("cursor blit aliases its source"));
        }
        let [x0, y0, x1, y1] = self
            .source_rect()
            .ok_or_else(|| io::Error::other("cursor requires shader"))?;
        let size = self.geometry.physical_size;
        unsafe {
            for _ in 0..8 {
                if gl.get_error() == glow::NO_ERROR {
                    break;
                }
            }
            let previous_read = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
            let previous_draw = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            let scissor = gl.is_enabled(glow::SCISSOR_TEST);
            if scissor {
                gl.disable(glow::SCISSOR_TEST);
            }
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(source));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(destination));
            gl.blit_framebuffer(
                x0,
                y0,
                x1,
                y1,
                0,
                0,
                size.width as i32,
                size.height as i32,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            let error = gl.get_error();
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, previous_read);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, previous_draw);
            if scissor {
                gl.enable(glow::SCISSOR_TEST);
            }
            if error != glow::NO_ERROR {
                return Err(io::Error::other(format!(
                    "cursor GPU blit failed: 0x{error:04x}"
                )));
            }
        }
        Ok(())
    }
}

/// Lazily compiled once per owning EGL domain. The shader is only needed
/// for transposed/cropped/alpha-modulated images; ordinary images keep blit.
pub(crate) struct CursorGpuShader {
    program: glow::Program,
    vao: glow::VertexArray,
    sampler: glow::Sampler,
    uv_origin: glow::UniformLocation,
    uv_dx: glow::UniformLocation,
    uv_dy: glow::UniformLocation,
    opacity: glow::UniformLocation,
    image: glow::UniformLocation,
}

impl CursorGpuShader {
    pub(crate) fn new(gl: &glow::Context) -> io::Result<Self> {
        const VERT: &str = r#"#version 300 es
precision highp float;
out vec2 uv;
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    uv = p;
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}"#;
        const FRAG: &str = r#"#version 300 es
precision highp float;
in vec2 uv;
uniform highp sampler2D image;
uniform vec2 uv_origin;
uniform vec2 uv_dx;
uniform vec2 uv_dy;
uniform float opacity;
out vec4 color;
void main() {
    vec2 raw = uv_origin + uv.x * uv_dx + uv.y * uv_dy;
    color = texture(image, raw) * opacity;
}"#;
        let program = super::program::create_program_from_sources(gl, VERT, FRAG)
            .map_err(|err| io::Error::other(err.to_string()))?;
        unsafe {
            let retire_program = || {
                gl.delete_program(program);
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::ShaderProgram,
                    None,
                );
            };
            let vao = match gl.create_vertex_array() {
                Ok(value) => value,
                Err(err) => {
                    retire_program();
                    return Err(io::Error::other(err));
                }
            };
            let sampler = match gl.create_sampler() {
                Ok(value) => value,
                Err(err) => {
                    gl.delete_vertex_array(vao);
                    retire_program();
                    return Err(io::Error::other(err));
                }
            };
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            let result = (|| {
                let uniform = |name| {
                    gl.get_uniform_location(program, name).ok_or_else(|| {
                        io::Error::other(format!("missing cursor shader uniform {name}"))
                    })
                };
                Ok(Self {
                    program,
                    vao,
                    sampler,
                    uv_origin: uniform("uv_origin")?,
                    uv_dx: uniform("uv_dx")?,
                    uv_dy: uniform("uv_dy")?,
                    opacity: uniform("opacity")?,
                    image: uniform("image")?,
                })
            })();
            if result.is_err() {
                gl.delete_sampler(sampler);
                gl.delete_vertex_array(vao);
                retire_program();
            }
            result
        }
    }

    fn draw(
        &self,
        gl: &glow::Context,
        plan: CursorGpuPlan,
        source: glow::Texture,
        destination: glow::Framebuffer,
    ) -> io::Result<()> {
        const DISABLED: [u32; 9] = [
            glow::BLEND,
            glow::DEPTH_TEST,
            glow::STENCIL_TEST,
            glow::CULL_FACE,
            glow::SCISSOR_TEST,
            glow::DITHER,
            glow::RASTERIZER_DISCARD,
            glow::SAMPLE_ALPHA_TO_COVERAGE,
            glow::SAMPLE_COVERAGE,
        ];
        let size = plan.geometry.physical_size;
        let uv = plan.uv;
        unsafe {
            for _ in 0..8 {
                if gl.get_error() == glow::NO_ERROR {
                    break;
                }
            }
            let old_draw = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            let old_program = gl.get_parameter_program(glow::CURRENT_PROGRAM);
            let old_vao = gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING);
            let old_active = gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32;
            let mut old_viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut old_viewport);
            let old_mask = gl.get_parameter_bool_array::<4>(glow::COLOR_WRITEMASK);
            let enabled = DISABLED.map(|cap| gl.is_enabled(cap));
            gl.active_texture(glow::TEXTURE0);
            let old_texture = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let old_sampler = gl.get_parameter_sampler(glow::SAMPLER_BINDING);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(destination));
            let result = if gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER)
                != glow::FRAMEBUFFER_COMPLETE
            {
                Err(io::Error::other("cursor shader framebuffer incomplete"))
            } else {
                for cap in DISABLED {
                    gl.disable(cap);
                }
                gl.color_mask(true, true, true, true);
                gl.viewport(0, 0, size.width as i32, size.height as i32);
                gl.use_program(Some(self.program));
                gl.bind_vertex_array(Some(self.vao));
                gl.bind_texture(glow::TEXTURE_2D, Some(source));
                gl.bind_sampler(0, Some(self.sampler));
                gl.uniform_1_i32(Some(&self.image), 0);
                gl.uniform_2_f32(Some(&self.uv_origin), uv.top_left[0], uv.top_left[1]);
                gl.uniform_2_f32(
                    Some(&self.uv_dx),
                    uv.top_right[0] - uv.top_left[0],
                    uv.top_right[1] - uv.top_left[1],
                );
                gl.uniform_2_f32(
                    Some(&self.uv_dy),
                    uv.bottom_left[0] - uv.top_left[0],
                    uv.bottom_left[1] - uv.top_left[1],
                );
                gl.uniform_1_f32(
                    Some(&self.opacity),
                    (f64::from(plan.alpha) / f64::from(u32::MAX)) as f32,
                );
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                let error = gl.get_error();
                if error == glow::NO_ERROR {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "cursor shader failed: {error:#x}"
                    )))
                }
            };
            gl.bind_sampler(0, old_sampler);
            gl.bind_texture(glow::TEXTURE_2D, old_texture);
            gl.active_texture(old_active);
            gl.bind_vertex_array(old_vao);
            gl.use_program(old_program);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, old_draw);
            gl.viewport(
                old_viewport[0],
                old_viewport[1],
                old_viewport[2],
                old_viewport[3],
            );
            gl.color_mask(old_mask[0], old_mask[1], old_mask[2], old_mask[3]);
            for (cap, was_enabled) in DISABLED.into_iter().zip(enabled) {
                if was_enabled {
                    gl.enable(cap);
                } else {
                    gl.disable(cap);
                }
            }
            result
        }
    }

    pub(crate) fn destroy(self, gl: &glow::Context) {
        unsafe {
            gl.delete_sampler(self.sampler);
            gl.delete_vertex_array(self.vao);
            gl.delete_program(self.program);
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ShaderProgram,
            None,
        );
    }
}

/// Nonblocking acquire qualification. Pending or failed fences fall back to
/// normal composition; no wait on the renderer's critical path.
fn acquire_ready(fd: BorrowedFd<'_>) -> io::Result<bool> {
    let mut p = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let result = unsafe { libc::poll(&mut p, 1, 0) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    if p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
        return Err(io::Error::other("cursor acquire fence failed"));
    }
    Ok(result > 0 && p.revents & libc::POLLIN != 0)
}

/// Both buffers must be independently owned and non-aliasing, on the current
/// EGL context. No sampling occurs until acquire signals. On successful
/// return the caller owns the completion fence and MUST retain source and
/// destination until it signals. A failure after issuing GL work drains that
/// work before returning, so the caller can safely fall back.
#[allow(clippy::too_many_arguments)]
pub(crate) fn normalize_cursor_dmabuf(
    egl: &EglInstance,
    display: egl::Display,
    gl: &glow::Context,
    image_target: GlEglImageTargetTexture2DOes,
    fences: NativeFenceFunctions,
    shader: &mut Option<CursorGpuShader>,
    plan: CursorGpuPlan,
    source: &DmabufBufferHandle,
    destination: &DmabufBufferHandle,
    acquire: BorrowedFd<'_>,
) -> io::Result<OwnedFd> {
    normalize_cursor_dmabuf_impl(
        egl,
        display,
        gl,
        image_target,
        fences,
        shader,
        plan,
        source,
        destination,
        acquire,
        true,
    )
}

/// A separately qualified, compositor-owned tiled intermediate, never a
/// KMS destination. The caller supplies its exact EGL/Vulkan modifier.
#[cfg(feature = "vulkan-cursor")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn normalize_cursor_intermediate(
    egl: &EglInstance,
    display: egl::Display,
    gl: &glow::Context,
    image_target: GlEglImageTargetTexture2DOes,
    fences: NativeFenceFunctions,
    shader: &mut Option<CursorGpuShader>,
    plan: CursorGpuPlan,
    source: &DmabufBufferHandle,
    destination: &DmabufBufferHandle,
    acquire: BorrowedFd<'_>,
) -> io::Result<OwnedFd> {
    normalize_cursor_dmabuf_impl(
        egl,
        display,
        gl,
        image_target,
        fences,
        shader,
        plan,
        source,
        destination,
        acquire,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn normalize_cursor_dmabuf_impl(
    egl: &EglInstance,
    display: egl::Display,
    gl: &glow::Context,
    image_target: GlEglImageTargetTexture2DOes,
    fences: NativeFenceFunctions,
    shader: &mut Option<CursorGpuShader>,
    plan: CursorGpuPlan,
    source: &DmabufBufferHandle,
    destination: &DmabufBufferHandle,
    acquire: BorrowedFd<'_>,
    linear: bool,
) -> io::Result<OwnedFd> {
    plan.validate_source(source)?;
    plan.validate_destination(destination, linear)?;
    if !acquire_ready(acquire)? {
        return Err(io::Error::from(io::ErrorKind::WouldBlock));
    }
    // Import helpers may bind a texture temporarily. Restore the owning
    // renderer's binding even when either import fails.
    let previous_texture = unsafe { gl.get_parameter_texture(glow::TEXTURE_BINDING_2D) };
    let result = DmabufRenderTarget::import(egl, display, gl, image_target, source);
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, previous_texture);
    }
    let source = result?;
    let result = DmabufRenderTarget::import(egl, display, gl, image_target, destination);
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, previous_texture);
    }
    let destination = match result {
        Ok(target) => target,
        Err(error) => {
            source.destroy(gl, egl, display);
            return Err(error);
        }
    };
    let result = if plan.blit_axes.is_some() {
        plan.blit(gl, source.framebuffer(), destination.framebuffer())
    } else {
        if shader.is_none() {
            match CursorGpuShader::new(gl) {
                Ok(value) => *shader = Some(value),
                Err(error) => {
                    destination.destroy(gl, egl, display);
                    source.destroy(gl, egl, display);
                    return Err(error);
                }
            }
        }
        shader
            .as_ref()
            .unwrap()
            .draw(gl, plan, source.texture(), destination.framebuffer())
    }
    .and_then(|()| {
        NativeRenderFence::export_submission_fd(egl, display, gl, fences)
            .map_err(|error| io::Error::other(error.to_string()))
    });
    if result.is_err() {
        unsafe {
            gl.finish();
        }
    }
    destination.destroy(gl, egl, display);
    source.destroy(gl, egl, display);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::{compositor::transform_buffer_pixel, render_backend::buffer::BufferSize};
    use std::os::fd::{AsFd, FromRawFd};

    fn plan(transform: Transform) -> CursorGpuPlan {
        CursorGpuPlan::new(
            CursorSize::new(8, 4),
            2,
            transform,
            CursorHotspot::new(1, 1),
            1.5,
            (64, 64),
        )
        .unwrap()
    }

    #[test]
    fn cursor_gpu_plan_matches_wayland_axis_orientation_and_geometry() {
        for transform in [
            Transform::Normal,
            Transform::_180,
            Transform::Flipped,
            Transform::Flipped180,
        ] {
            let p = plan(transform);
            assert_eq!(p.geometry.physical_size, CursorSize::new(6, 3));
            assert_eq!(p.geometry.physical_hotspot, CursorHotspot::new(2, 2));
            let [x0, y0, x1, y1] = p.source_rect().unwrap();
            for y in 0..4 {
                for x in 0..8 {
                    let mapped = (
                        if x0 > x1 { 7 - x } else { x },
                        if y0 > y1 { 3 - y } else { y },
                    );
                    assert_eq!(
                        transform_buffer_pixel(x, y, BufferSize::new(8, 4).unwrap(), transform),
                        Some(mapped)
                    );
                }
            }
        }
    }

    #[test]
    fn cursor_gpu_plan_rejects_unrepresentable_geometry() {
        for scale in [0.0, f64::NAN, f64::INFINITY, 10.0] {
            assert!(
                CursorGpuPlan::new(
                    CursorSize::new(8, 4),
                    1,
                    Transform::Normal,
                    CursorHotspot::new(0, 0),
                    scale,
                    (16, 16)
                )
                .is_err()
            );
        }
    }

    #[test]
    fn cursor_gpu_blit_scales_and_flips_rgba_without_disturbing_bindings() {
        let harness = super::super::tests::GlesEffectTestHarness::new(8, 8);
        let gl = &harness.gl;
        let pixels = [255u8, 0, 0, 255, 0, 128, 0, 128, 0, 0, 64, 64, 0, 0, 0, 0];
        unsafe {
            let target = |w, h, data: Option<&[u8]>| {
                let tex = gl.create_texture().unwrap();
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    w,
                    h,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(data),
                );
                let fb = gl.create_framebuffer().unwrap();
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(tex),
                    0,
                );
                assert_eq!(
                    gl.check_framebuffer_status(glow::FRAMEBUFFER),
                    glow::FRAMEBUFFER_COMPLETE
                );
                (tex, fb)
            };
            let (src_tex, src) = target(2, 2, Some(&pixels));
            let (dst_tex, dst) = target(4, 4, None);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(dst));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(src));
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(0, 0, 1, 1);
            let plan = CursorGpuPlan::new(
                CursorSize::new(2, 2),
                1,
                Transform::_180,
                CursorHotspot::new(0, 0),
                2.0,
                (64, 64),
            )
            .unwrap();
            plan.blit(gl, src, dst).unwrap();
            assert_eq!(
                gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING),
                Some(dst)
            );
            assert_eq!(
                gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING),
                Some(src)
            );
            assert!(gl.is_enabled(glow::SCISSOR_TEST));
            let mut actual = [0u8; 64];
            gl.read_pixels(
                0,
                0,
                4,
                4,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut actual)),
            );
            for y in 0..4 {
                for x in 0..4 {
                    let source = ((1 - y / 2) * 2 + (1 - x / 2)) * 4;
                    let destination = (y * 4 + x) * 4;
                    assert_eq!(
                        &actual[destination..destination + 4],
                        &pixels[source..source + 4]
                    );
                }
            }
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(src);
            gl.delete_framebuffer(dst);
            gl.delete_texture(src_tex);
            gl.delete_texture(dst_tex);
        }
    }

    #[test]
    fn cursor_gpu_shader_all_orientations_crop_and_premultiplied_alpha() {
        let harness = super::super::tests::GlesEffectTestHarness::new(8, 8);
        let gl = &harness.gl;
        let pixels: Vec<u8> = (0..8u8).flat_map(|n| [n * 12, n * 6, n * 2, 200]).collect();
        let shader = CursorGpuShader::new(gl).unwrap();
        unsafe {
            let source = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                4,
                2,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&pixels)),
            );
            let target = gl.create_texture().unwrap();
            // Instantiate the texture object before attaching its name.
            gl.bind_texture(glow::TEXTURE_2D, Some(target));
            let fb = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(fb));
            gl.framebuffer_texture_2d(
                glow::DRAW_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(target),
                0,
            );
            for transform in [
                Transform::Normal,
                Transform::_90,
                Transform::_180,
                Transform::_270,
                Transform::Flipped,
                Transform::Flipped90,
                Transform::Flipped180,
                Transform::Flipped270,
            ] {
                let plan = CursorGpuPlan::new(
                    CursorSize::new(4, 2),
                    1,
                    transform,
                    CursorHotspot::new(0, 0),
                    1.0,
                    (64, 64),
                )
                .unwrap();
                let size = plan.geometry.physical_size;
                gl.bind_texture(glow::TEXTURE_2D, Some(target));
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    size.width as i32,
                    size.height as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(None),
                );
                shader.draw(gl, plan, source, fb).unwrap();
                let mut actual = [0u8; 32];
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fb));
                gl.read_pixels(
                    0,
                    0,
                    size.width as i32,
                    size.height as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut actual)),
                );
                for y in 0..2 {
                    for x in 0..4 {
                        let (dx, dy) =
                            transform_buffer_pixel(x, y, BufferSize::new(4, 2).unwrap(), transform)
                                .unwrap();
                        let src = ((y * 4 + x) * 4) as usize;
                        let dst = ((dy * size.width + dx) * 4) as usize;
                        assert_eq!(
                            &actual[dst..dst + 4],
                            &pixels[src..src + 4],
                            "{transform:?}"
                        );
                    }
                }
            }
            let plan = CursorGpuPlan::with_viewport(
                CursorSize::new(4, 2),
                1,
                Transform::_90,
                CursorHotspot::new(1, 1),
                1.0,
                (64, 64),
                Some(SurfaceGeometryRect::new(0.0, 1.0, 2.0, 2.0)),
                BufferSize::new(4, 4),
                u32::MAX / 2 + 1,
            )
            .unwrap();
            assert!(plan.blit_axes.is_none());
            assert_eq!(plan.geometry.physical_size, CursorSize::new(4, 4));
            gl.bind_texture(glow::TEXTURE_2D, Some(target));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                4,
                4,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(0, 0, 1, 1);
            gl.color_mask(false, true, false, true);
            gl.viewport(2, 3, 5, 6);
            gl.active_texture(glow::TEXTURE1);
            shader.draw(gl, plan, source, fb).unwrap();
            assert!(gl.is_enabled(glow::SCISSOR_TEST));
            assert_eq!(
                gl.get_parameter_bool_array::<4>(glow::COLOR_WRITEMASK),
                [false, true, false, true]
            );
            assert_eq!(
                gl.get_parameter_i32(glow::ACTIVE_TEXTURE),
                glow::TEXTURE1 as i32
            );
            let mut viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            assert_eq!(viewport, [2, 3, 5, 6]);
            let mut actual = [0u8; 64];
            gl.read_pixels(
                0,
                0,
                4,
                4,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut actual)),
            );
            for y in 0..4 {
                for x in 0..4 {
                    let raw_x = 1 + y / 2;
                    let raw_y = 1 - x / 2;
                    let src = (raw_y * 4 + raw_x) * 4;
                    let dst = (y * 4 + x) * 4;
                    for c in 0..4 {
                        assert_eq!(actual[dst + c], pixels[src + c] / 2);
                    }
                }
            }
            gl.active_texture(glow::TEXTURE0);
            gl.disable(glow::SCISSOR_TEST);
            gl.color_mask(true, true, true, true);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fb);
            gl.delete_texture(source);
            gl.delete_texture(target);
        }
        shader.destroy(gl);
    }

    #[test]
    fn cursor_gpu_viewport_rejects_invalid_crop_and_hotspot() {
        for crop in [
            SurfaceGeometryRect::new(-1.0, 0.0, 2.0, 2.0),
            SurfaceGeometryRect::new(0.0, 0.0, 9.0, 2.0),
            SurfaceGeometryRect::new(0.0, 0.0, 1.5, 2.0),
        ] {
            assert!(
                CursorGpuPlan::with_viewport(
                    CursorSize::new(4, 4),
                    1,
                    Transform::Normal,
                    CursorHotspot::new(0, 0),
                    1.0,
                    (64, 64),
                    Some(crop),
                    None,
                    u32::MAX
                )
                .is_err()
            );
        }
        assert!(
            CursorGpuPlan::with_viewport(
                CursorSize::new(4, 4),
                1,
                Transform::Normal,
                CursorHotspot::new(3, 3),
                1.0,
                (64, 64),
                Some(SurfaceGeometryRect::new(0.0, 0.0, 2.0, 2.0)),
                None,
                u32::MAX
            )
            .is_err()
        );
    }

    #[test]
    fn cursor_gpu_acquire_is_nonblocking_and_rejects_failed_fds() {
        let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        assert!(raw >= 0);
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        assert!(!acquire_ready(fd.as_fd()).unwrap());
        let signal = 1u64.to_ne_bytes();
        assert_eq!(unsafe { libc::write(raw, signal.as_ptr().cast(), 8) }, 8);
        assert!(acquire_ready(fd.as_fd()).unwrap());
        let mut pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let read = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
        drop(unsafe { OwnedFd::from_raw_fd(pipe[1]) });
        assert!(acquire_ready(read.as_fd()).is_err());
    }
}
