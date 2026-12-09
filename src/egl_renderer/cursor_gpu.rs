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
    compositor::RenderableSurface,
    cursor_geometry::{CursorGeometry, CursorHotspot, CursorSize, geometry_for_surface},
    render_backend::buffer::{DmabufBufferHandle, DrmFormat, DrmModifier},
};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
};
use wayland_server::protocol::wl_output::Transform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CursorGpuPlan {
    source: CursorSize,
    pub(crate) geometry: CursorGeometry,
    flip_x: bool,
    flip_y: bool,
}

impl CursorGpuPlan {
    pub(crate) fn for_surface(
        surface: &RenderableSurface,
        hotspot: (i32, i32),
        output_scale: f64,
        output_transform: u32,
        limit: (u32, u32),
    ) -> io::Result<Self> {
        let buffer = surface
            .dmabuf_handle()
            .ok_or_else(|| io::Error::other("cursor has no DMA-BUF"))?;
        if !surface.alpha_is_identity()
            || surface.viewport_source.is_some()
            || surface.viewport_destination.is_some()
            || output_transform != 0
        {
            return Err(io::Error::other("cursor requires shader normalization"));
        }
        let size = buffer.size();
        let plan = Self::new(
            CursorSize::new(size.width, size.height),
            surface.buffer_scale,
            surface.buffer_transform,
            CursorHotspot::new(hotspot.0, hotspot.1),
            output_scale,
            limit,
        )?;
        if plan.geometry.logical_size != CursorSize::new(surface.width, surface.height) {
            return Err(io::Error::other("cursor surface geometry changed"));
        }
        plan.validate_source(buffer)?;
        Ok(plan)
    }

    pub(crate) fn new(
        source: CursorSize,
        scale: u32,
        transform: Transform,
        hotspot: CursorHotspot,
        output_scale: f64,
        limit: (u32, u32),
    ) -> io::Result<Self> {
        if !output_scale.is_finite()
            || output_scale <= 0.0
            || source.width > 4096
            || source.height > 4096
        {
            return Err(io::Error::other("cursor source or scale out of range"));
        }
        let (flip_x, flip_y) = match transform {
            Transform::Normal => (false, false),
            Transform::_180 => (true, true),
            Transform::Flipped => (true, false),
            Transform::Flipped180 => (false, true),
            _ => {
                return Err(io::Error::other(
                    "quarter-turn requires shader normalization",
                ));
            }
        };
        let geometry = geometry_for_surface(source, scale, transform, None, hotspot, output_scale)
            .map_err(io::Error::other)?;
        if geometry.physical_size.width > limit.0
            || geometry.physical_size.height > limit.1
            || geometry.physical_size.width > i32::MAX as u32
            || geometry.physical_size.height > i32::MAX as u32
        {
            return Err(io::Error::other("cursor destination exceeds plane extent"));
        }
        Ok(Self {
            source,
            geometry,
            flip_x,
            flip_y,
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

    fn validate_destination(self, buffer: &DmabufBufferHandle) -> io::Result<()> {
        let size = buffer.size();
        let [plane] = buffer.planes() else {
            return Err(io::Error::other("cursor destination must have one plane"));
        };
        let descriptor = plane.descriptor();
        if buffer.format() != DrmFormat::Argb8888
            || descriptor.modifier != DrmModifier::LINEAR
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

    fn source_rect(self) -> [i32; 4] {
        let (w, h) = (self.source.width as i32, self.source.height as i32);
        let (x0, x1) = if self.flip_x { (w, 0) } else { (0, w) };
        let (y0, y1) = if self.flip_y { (h, 0) } else { (0, h) };
        [x0, y0, x1, y1]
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
        let [x0, y0, x1, y1] = self.source_rect();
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
    plan: CursorGpuPlan,
    source: &DmabufBufferHandle,
    destination: &DmabufBufferHandle,
    acquire: BorrowedFd<'_>,
) -> io::Result<OwnedFd> {
    plan.validate_source(source)?;
    plan.validate_destination(destination)?;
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
    let result = plan
        .blit(gl, source.framebuffer(), destination.framebuffer())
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
            let [x0, y0, x1, y1] = p.source_rect();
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
        for transform in [
            Transform::_90,
            Transform::_270,
            Transform::Flipped90,
            Transform::Flipped270,
        ] {
            assert!(
                CursorGpuPlan::new(
                    CursorSize::new(8, 4),
                    1,
                    transform,
                    CursorHotspot::new(0, 0),
                    1.0,
                    (64, 64)
                )
                .is_err()
            );
        }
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
