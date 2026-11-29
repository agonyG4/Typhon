//! Renderer-side bridge between the lazy Vulkan conversion queue and EGL.
//! No GL or Vulkan work is performed for RGB surfaces.
use super::super::{
    EglInstance, RendererResult,
    native_fence::{NativeFenceFunctions, NativeRenderFence, wait_native_acquire},
};
use super::{EglImageResource, dmabuf_import::DmabufImporter, image::destroy_image_resource};
use glow::HasContext;
use khronos_egl as egl;
use oblivion_one::compositor::RenderableSurface;
use oblivion_one::render_backend::{
    buffer::{BufferId, BufferIdAllocator, BufferIdentity, DmabufBufferHandle},
    vulkan_yuv::{
        ConsumerRelease, LazyYuvBackend, RgbOutputLease, RgbOutputPool, export_dmabuf_read_acquire,
        import_dmabuf_read_completion,
    },
    yuv::{Yuv420Conversion, Yuv420Format},
};
use std::{
    collections::HashMap,
    fs::OpenOptions,
    io,
    os::fd::{AsFd, OwnedFd},
    os::unix::fs::MetadataExt,
};

pub(in crate::egl_renderer) struct YuvTextureLease {
    pub(in crate::egl_renderer) texture: glow::Texture,
    // The producer may retire its source only after this completion fence.
    // None means the Vulkan export was already signaled.
    pub(in crate::egl_renderer) source_completion: Option<OwnedFd>,
    lease: RgbOutputLease,
}

pub(super) struct YuvRenderBridge {
    backend: LazyYuvBackend,
    pool: RgbOutputPool,
    textures: HashMap<BufferId, EglImageResource>,
    render_node: (i64, i64),
    fences: NativeFenceFunctions,
    output_ids: BufferIdAllocator,
    surface_leases: HashMap<u32, ConvertedSurface>,
}
struct ConvertedSurface {
    source_id: BufferId,
    generation: u64,
    commit_sequence: u64,
    conversion: Yuv420Conversion,
    lease: YuvTextureLease,
}
impl ConvertedSurface {
    fn matches(&self, surface: &RenderableSurface) -> bool {
        self.source_id == surface.buffer_id()
            && self.commit_sequence == surface.commit_sequence.0
            && surface.buffer.yuv_conversion() == Some(self.conversion)
    }
}

/// Separate runtime opt-in; merely building the feature does not admit YUV.
pub(super) fn experimental_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("TYPHON_EXPERIMENTAL_VULKAN_YUV").is_ok_and(|v| v == "1"))
}

/// Only the independently imported linear NV12 layout has passed the
/// renderer pixel test. A Vulkan modifier feature bit alone is not proof of
/// producer/consumer memory-layout compatibility.
pub(super) fn qualified_experimental_surface(surface: &RenderableSurface) -> bool {
    if oblivion_one::render_backend::vulkan_yuv::experimental_wayland_yuv_enabled() {
        return surface.buffer.yuv_conversion().is_some()
            && surface.dmabuf_handle().is_some_and(|h| {
                oblivion_one::render_backend::vulkan_yuv::validate_experimental_yuv_handle(h)
                    .is_ok()
            });
    }
    surface
        .buffer
        .yuv_conversion()
        .is_some_and(|c| c.format == Yuv420Format::Nv12)
        && surface.dmabuf_handle().is_some_and(|handle| {
            handle.planes().len() == 2
                && handle
                    .planes()
                    .iter()
                    .all(|plane| plane.descriptor().modifier.0 == 0)
        })
}

impl YuvRenderBridge {
    pub(super) fn new(egl: &EglInstance, display: egl::Display) -> RendererResult<Self> {
        let (path, device) =
            super::super::dmabuf::query_egl_main_device(egl, display).ok_or_else(|| {
                io::Error::other("YUV conversion requires an identified EGL DRM render node")
            })?;
        // Do not create a Vulkan device for a different GPU or guess a
        // render node when EGL only exposed a primary/card device.
        let file = OpenOptions::new().read(true).write(true).open(&path)?;
        if file.metadata()?.rdev() != device || !path.starts_with("/dev/dri/renderD") {
            return Err(io::Error::other("EGL did not expose a matching DRM render node").into());
        }
        let fd: OwnedFd = file.into();
        let modifiers = super::super::dmabuf::query_egl_renderable_dmabuf_formats(egl, display)
            .into_iter()
            .filter(|f| f.format.as_fourcc() == u32::from_le_bytes(*b"AB24"))
            .map(|f| f.modifier.0)
            .collect();
        let pool = RgbOutputPool::new(fd, modifiers)?;
        let fences = NativeFenceFunctions::load(egl, display)?;
        Ok(Self {
            backend: LazyYuvBackend::default(),
            pool,
            textures: HashMap::new(),
            render_node: (
                i64::from(libc::major(device)),
                i64::from(libc::minor(device)),
            ),
            fences,
            output_ids: BufferIdAllocator::default(),
            surface_leases: HashMap::new(),
        })
    }

    #[cfg(all(test, feature = "vulkan-yuv-qualification"))]
    pub(super) fn test_pool_stats(&self) -> (usize, u64) {
        (self.pool.slot_count(), self.pool.allocation_bytes())
    }

    pub(super) fn surface_texture(&self, id: u32) -> Option<glow::Texture> {
        self.surface_leases.get(&id).map(|s| s.lease.texture)
    }
    pub(super) fn surface_identity(&self, id: u32) -> Option<(u64, u64)> {
        self.surface_leases
            .get(&id)
            .map(|s| (s.source_id.get(), s.generation))
    }
    pub(super) fn retire_stale(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        canonical: &[RenderableSurface],
        lifecycle: &[RenderableSurface],
        cursor: Option<&RenderableSurface>,
    ) -> RendererResult<()> {
        let stale: Vec<_> = self
            .surface_leases
            .iter()
            .filter_map(|(&id, entry)| {
                (!canonical
                    .iter()
                    .chain(lifecycle)
                    .chain(cursor)
                    .any(|surface| surface.surface_id == id && entry.matches(surface)))
                .then_some(id)
            })
            .collect();
        for id in stale {
            if let Some(entry) = self.surface_leases.remove(&id) {
                self.release(gl, egl, display, entry.lease)?;
            }
        }
        Ok(())
    }
    pub(super) fn retire_surface(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        id: u32,
    ) -> RendererResult<()> {
        if let Some(entry) = self.surface_leases.remove(&id) {
            self.release(gl, egl, display, entry.lease)?;
        }
        Ok(())
    }
    pub(super) fn prepare_committed_surface(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        surface: &RenderableSurface,
    ) -> RendererResult<()> {
        let conversion = surface
            .buffer
            .yuv_conversion()
            .ok_or_else(|| io::Error::other("missing committed YUV metadata"))?;
        if !qualified_experimental_surface(surface) {
            return Err(io::Error::other(
                "YUV surface outside the qualified experimental contract",
            )
            .into());
        }
        if self
            .surface_leases
            .get_mut(&surface.surface_id)
            .is_some_and(|entry| {
                if entry.matches(surface) {
                    entry.generation = surface.generation;
                    true
                } else {
                    false
                }
            })
        {
            return Ok(());
        }
        if let Some(entry) = self.surface_leases.remove(&surface.surface_id) {
            self.release(gl, egl, display, entry.lease)?;
        }
        let source = surface
            .dmabuf_handle()
            .ok_or_else(|| io::Error::other("YUV source is not a DMA-BUF"))?;
        // The native transaction scheduler has already admitted explicit
        // acquire points. Export any implicit producer write fence as well.
        let acquire = export_dmabuf_read_acquire(source)?;
        let mut ids = std::mem::take(&mut self.output_ids);
        let result = self.prepare(
            gl,
            egl,
            display,
            &mut ids,
            surface.buffer_identity(),
            source,
            conversion,
            Some(acquire),
        );
        self.output_ids = ids;
        let lease = result?;
        self.surface_leases.insert(
            surface.surface_id,
            ConvertedSurface {
                source_id: surface.buffer_id(),
                generation: surface.generation,
                commit_sequence: surface.commit_sequence.0,
                conversion,
                lease,
            },
        );
        Ok(())
    }

    fn evict_retired(&mut self, gl: &glow::Context, egl: &EglInstance, display: egl::Display) {
        let retired: Vec<_> = self
            .textures
            .keys()
            .copied()
            .filter(|id| !self.pool.contains_buffer(*id))
            .collect();
        for id in retired {
            if let Some(image) = self.textures.remove(&id) {
                destroy_image_resource(gl, egl, display, image);
            }
        }
    }

    pub(super) fn prepare(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        ids: &mut BufferIdAllocator,
        source_id: &BufferIdentity,
        source: &DmabufBufferHandle,
        conversion: Yuv420Conversion,
        acquire: Option<OwnedFd>,
    ) -> RendererResult<YuvTextureLease> {
        let backend = self
            .backend
            .get_or_init(self.render_node.0, self.render_node.1)?;
        let result = self
            .pool
            .convert(backend, ids, source_id, source, conversion, acquire);
        self.evict_retired(gl, egl, display);
        let mut lease = result?;
        let id = lease.buffer_id();
        let texture_result = (|| {
            let source_completion = lease.ready.as_ref().map(OwnedFd::try_clone).transpose()?;
            if let Some(fd) = source_completion.as_ref() {
                import_dmabuf_read_completion(source, fd.as_fd())?;
            }
            // EGL waits on the Vulkan submission fence on the GPU. No
            // CPU wait or readback is required for the intermediate.
            if let Some(ready) = lease.ready.take() {
                wait_native_acquire(egl, display, ready)?;
            }
            if let Some(existing) = self.textures.get(&id) {
                return Ok((existing.texture, source_completion));
            }
            let previous = unsafe { gl.get_parameter_texture(glow::TEXTURE_BINDING_2D) };
            let importer = DmabufImporter::new(super::super::load_egl_image_target_texture_2d(egl));
            let result = importer.create_resource(gl, egl, display, &lease.handle);
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, previous);
            }
            let image = result?;
            let texture = image.texture;
            self.textures.insert(id, image);
            Ok((texture, source_completion))
        })();
        match texture_result {
            Ok((texture, source_completion)) => Ok(YuvTextureLease {
                texture,
                source_completion,
                lease,
            }),
            Err(err) => {
                // No GLES sampling has occurred. The pool separately
                // tracks in-flight Vulkan work and will not reuse early.
                self.backend
                    .get_or_init(self.render_node.0, self.render_node.1)?
                    .finish_pending_on_failure()?;
                self.pool.release(lease, ConsumerRelease::AlreadyComplete)?;
                Err(err)
            }
        }
    }

    /// Call after the final scene/capture/lifecycle draw that samples the
    /// texture. Release with a GPU fence, not a CPU-side completion guess.
    pub(super) fn release(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        lease: YuvTextureLease,
    ) -> RendererResult<()> {
        let release = match NativeRenderFence::export_submission_fd(egl, display, gl, self.fences) {
            Ok(fd) => ConsumerRelease::Fence(fd),
            Err(error) => {
                eprintln!("Typhon YUV release-fence export failed: {error}");
                unsafe {
                    gl.finish();
                }
                ConsumerRelease::AlreadyComplete
            }
        };
        self.pool.release(lease.lease, release)
    }

    pub(super) fn destroy(mut self, gl: &glow::Context, egl: &EglInstance, display: egl::Display) {
        if !self.surface_leases.is_empty() {
            unsafe {
                gl.finish();
            }
        }
        self.surface_leases.clear();
        for (_, image) in self.textures.drain() {
            destroy_image_resource(gl, egl, display, image);
        }
        // Backend teardown retires in-flight jobs before destroying the
        // Vulkan device. The normal submission path never waits for idle.
    }
}

#[cfg(all(test, feature = "vulkan-yuv-qualification"))]
mod qualification_tests {
    use super::*;
    use oblivion_one::render_backend::{
        egl_gles::{EglYuvMatrix, EglYuvRange},
        vulkan_yuv::{VulkanYuvBackend, qualification},
        yuv::Chroma420Location,
    };

    #[test]
    #[ignore = "real GPU DMA-BUF Vulkan/GLES qualification"]
    fn vulkan_yuv_renderer_bridge_real_pixels_and_reuse() {
        check_renderer_bridge(0);
    }

    #[test]
    #[ignore = "real GPU block-linear cross-import qualification"]
    fn vulkan_yuv_renderer_bridge_block_linear_pixels() {
        check_renderer_bridge(0x0300000000606011);
    }

    fn check_renderer_bridge(modifier: u64) {
        let harness = super::super::super::tests::GlesEffectTestHarness::new(64, 64);
        let gl = &harness.gl;
        let egl = &harness.egl;
        let display = harness.display;
        let mut bridge = YuvRenderBridge::new(egl, display).expect("EGL render-node bridge");
        let (major, minor) = bridge.render_node;
        let producer = VulkanYuvBackend::new(major, minor).unwrap();
        let mut ids = BufferIdAllocator::default();
        for format in [Yuv420Format::Nv12, Yuv420Format::P010] {
            let fourcc = match format {
                Yuv420Format::Nv12 => "NV12",
                Yuv420Format::P010 => "P010",
            };
            for modifier in [modifier] {
                let source = match qualification::exported_source(&producer, format, modifier) {
                    Ok(source) => source,
                    Err(err) => panic!("export {fourcc} modifier {modifier:x}: {err}"),
                };
                let source_id = ids.allocate().unwrap();
                let fence: Option<OwnedFd> = None; // the exported fixture is initialized by its producer
                let mut pixels = [0u8; 4];
                let fbo = unsafe { gl.create_framebuffer().unwrap() };
                for (range, expected) in [
                    (EglYuvRange::Full, 16u8),
                    (EglYuvRange::Limited, 0u8),
                    (EglYuvRange::Full, 16u8),
                ] {
                    let conversion = Yuv420Conversion {
                        format,
                        matrix: EglYuvMatrix::Bt709,
                        range,
                        chroma_location: Chroma420Location::Type5,
                    };
                    let acquire = if let Some(fd) = fence.as_ref() {
                        Some(fd.try_clone().unwrap())
                    } else {
                        Some(export_dmabuf_read_acquire(&source).unwrap())
                    };
                    let mut output_ids = std::mem::take(&mut bridge.output_ids);
                    let started = std::time::Instant::now();
                    let result = bridge.prepare(
                        gl,
                        egl,
                        display,
                        &mut output_ids,
                        &source_id,
                        &source,
                        conversion,
                        acquire,
                    );
                    bridge.output_ids = output_ids;
                    let lease = result.expect("real Vulkan/GLES submission");
                    let submit_us = started.elapsed().as_micros();
                    unsafe {
                        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                        gl.framebuffer_texture_2d(
                            glow::FRAMEBUFFER,
                            glow::COLOR_ATTACHMENT0,
                            glow::TEXTURE_2D,
                            Some(lease.texture),
                            0,
                        );
                        assert_eq!(
                            gl.check_framebuffer_status(glow::FRAMEBUFFER),
                            glow::FRAMEBUFFER_COMPLETE
                        );
                        gl.read_pixels(
                            31,
                            31,
                            1,
                            1,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelPackData::Slice(Some(&mut pixels)),
                        );
                        assert_eq!(gl.get_error(), glow::NO_ERROR);
                        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                    }
                    assert!(
                        pixels[..3].iter().all(|&p| p.abs_diff(expected) <= 1) && pixels[3] == 255,
                        "{fourcc} modifier {modifier:x} {range:?}: {pixels:?}, expected {expected}"
                    );
                    eprintln!(
                        "qualification {fourcc} {modifier:x} {range:?} pixel={pixels:?} submit_us={submit_us} pool={:?}",
                        bridge.test_pool_stats()
                    );
                    bridge.release(gl, egl, display, lease).unwrap();
                    assert_eq!(
                        bridge.pool.slot_count(),
                        1,
                        "pool must reuse the same allocation"
                    );
                }
                unsafe {
                    gl.delete_framebuffer(fbo);
                }
            }
        }
        bridge.destroy(gl, egl, display);
    }
}
