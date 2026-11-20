use std::{fs::OpenOptions, path::Path};

use oblivion_one::compositor::{
    OwnCompositorServer,
    gpu_protocol_capabilities::{
        GpuFormat, GpuProtocolCapabilities, GpuProtocolProbe, RenderNodeKind, inspect_render_node,
    },
};

use crate::{
    egl_renderer::{BufferAge, EglSceneDrawRequest},
    native_output::gpu_screencopy::GpuScreencopyTarget,
};

use super::*;

/// A GBM render-node session with a persistent offscreen target and no KMS
/// scanout, connector or seat ownership.
pub(crate) struct VirtualOutputRenderer {
    domain: AtomicRenderDomain,
    framebuffer: glow::Framebuffer,
    texture: glow::Texture,
}

impl VirtualOutputRenderer {
    pub(crate) fn new(
        path: &Path,
        width: u32,
        height: u32,
        server: &mut OwnCompositorServer,
    ) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let render_node = inspect_render_node(Some(&path));
        if render_node.kind != RenderNodeKind::RenderNode || !render_node.openable {
            return Err(io::Error::other(format!(
                "cannot use {} as a DRM render node",
                path.display()
            )));
        }
        let fd = OpenOptions::new().read(true).write(true).open(&path)?;
        let bootstrap = AtomicRenderDomainBootstrap::new(gbm::Device::new(OwnedFd::from(fd))?)?;
        let format = bootstrap
            .renderable_dmabuf_formats()
            .iter()
            .find(|format| format.format.as_fourcc() == u32::from_le_bytes(*b"XR24"))
            .ok_or_else(|| io::Error::other("EGL cannot render into XRGB8888 DMA-BUFs"))?;
        let format = DrmFormatModifierPair {
            fourcc: format.format.as_fourcc(),
            modifier: format.modifier.0,
        };
        let (domain, info) = bootstrap.initialize_renderer(width, height, format)?;
        let feedback = info.dmabuf_feedback;
        let device = render_node.device_identity;
        let gpu_format = |format: &EglGlesDmabufFormat| {
            GpuFormat::new(format.format.as_fourcc(), format.modifier.0)
        };
        let formats: Vec<_> = feedback.formats().iter().map(gpu_format).collect();
        if formats.is_empty() {
            return Err(io::Error::other("EGL reported no DMA-BUF import formats"));
        }
        let capabilities = GpuProtocolCapabilities::from_probe(GpuProtocolProbe {
            kms_device: None,
            dmabuf_device: device,
            render_node,
            importer_formats: formats,
            feedback_format_table: feedback
                .format_table_formats()
                .iter()
                .map(gpu_format)
                .collect(),
            feedback_main_device: device,
            feedback_tranches_valid: feedback
                .formats()
                .iter()
                .all(|format| feedback.format_table_formats().contains(format)),
            feedback_has_modifiers: feedback.format_table_formats().iter().any(|format| {
                format.modifier != oblivion_one::render_backend::buffer::DrmModifier::INVALID
            }),
            basic_import_valid: true,
            syncobj_device: None,
            syncobj_timeline_create: false,
            syncobj_timeline_import: false,
            wl_drm_prime: false,
            wl_drm_magic_authentication: false,
        });
        let (framebuffer, texture) = create_target(domain.gl.as_ref().unwrap(), width, height)?;
        server.set_dmabuf_feedback(feedback, device, Some(path.to_string_lossy().into_owned()));
        server.enable_gpu_buffer_protocols_with_capabilities(capabilities);
        eprintln!(
            "headless: rendering through {} on {}",
            info.egl_vendor,
            path.display()
        );
        Ok(Self {
            domain,
            framebuffer,
            texture,
        })
    }

    pub(crate) fn render(
        &mut self,
        request: EglSceneDrawRequest<'_>,
        targets: &mut [GpuScreencopyTarget],
        frame_id: u64,
    ) -> io::Result<()> {
        let domain = &mut self.domain;
        let display = domain.native_display.as_ref().unwrap();
        let scene = domain.scene.as_mut().unwrap();
        let outcome = scene.draw_scene_to_target(
            &display.egl,
            display.display,
            EglOutputRenderTarget {
                framebuffer: self.framebuffer,
                sampleable_texture: Some(self.texture),
                width: domain.width,
                height: domain.height,
                buffer_age: BufferAge::Value(0),
                framebuffer_origin: OutputFramebufferOrigin::TopLeftScanout,
            },
            request,
        );
        if let Ok(EglFrameOutcome::Rendered { .. }) = &outcome
            && !targets.is_empty()
        {
            domain.screencopy_destinations.blit_targets(
                &display.egl,
                display.display,
                domain.gl.as_ref().unwrap(),
                domain.image_target,
                self.framebuffer,
                (domain.width, domain.height),
                targets,
                |destination, region| scene.draw_capture_cursor(destination, region),
            );
        }
        // Buffer release and copy ready follow GPU completion in this loop.
        domain.finish_render_work();
        if let EglFrameOutcome::Rendered { commit, .. } = outcome.map_err(native_egl_io_error)? {
            domain.commit_presented(commit, OutputDamage::Full);
            if targets.iter().any(GpuScreencopyTarget::is_blitted) {
                let fence = domain.create_render_fence()?;
                for target in targets.iter_mut().filter(|target| target.is_blitted()) {
                    target.note_rendered(frame_id, fence.duplicate_completion_fd()?);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn capture(
        &mut self,
        request: EglSceneDrawRequest<'_>,
        include_cursor: bool,
    ) -> io::Result<Vec<u8>> {
        let display = self.domain.native_display.as_ref().unwrap();
        self.domain
            .scene
            .as_mut()
            .unwrap()
            .capture_scene(
                &display.egl,
                display.display,
                request,
                OutputFramebufferOrigin::TopLeftScanout,
                include_cursor,
            )
            .map_err(native_egl_io_error)
    }
}

impl Drop for VirtualOutputRenderer {
    fn drop(&mut self) {
        if self.domain.activate_context().is_ok() {
            let gl = self.domain.gl.as_ref().unwrap();
            unsafe {
                gl.delete_framebuffer(self.framebuffer);
                gl.delete_texture(self.texture);
            }
        }
    }
}

fn create_target(
    gl: &glow::Context,
    width: u32,
    height: u32,
) -> io::Result<(glow::Framebuffer, glow::Texture)> {
    unsafe {
        let framebuffer = gl.create_framebuffer().map_err(io::Error::other)?;
        let texture = match gl.create_texture() {
            Ok(texture) => texture,
            Err(error) => {
                gl.delete_framebuffer(framebuffer);
                return Err(io::Error::other(error));
            }
        };
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_storage_2d(
            glow::TEXTURE_2D,
            1,
            glow::RGBA8,
            width as i32,
            height as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.bind_texture(glow::TEXTURE_2D, None);
        if status == glow::FRAMEBUFFER_COMPLETE {
            Ok((framebuffer, texture))
        } else {
            gl.delete_framebuffer(framebuffer);
            gl.delete_texture(texture);
            Err(io::Error::other(format!(
                "incomplete virtual framebuffer ({status:#x})"
            )))
        }
    }
}
