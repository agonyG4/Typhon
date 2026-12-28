use std::{ffi::c_void, io, os::fd::OwnedFd, ptr};

mod virtual_output;
#[cfg(test)]
mod rgb_color_qualification;
#[cfg(all(test, feature = "vulkan-cursor-qualification"))]
mod cursor_vulkan_qualification;
pub(crate) use virtual_output::VirtualOutputRenderer;

use gbm::AsRaw as _;
use glow::HasContext;
use khronos_egl as egl;
use oblivion_one::native::scheduling_qos::{self, RenderRtPhase, RenderRtWorker};
use oblivion_one::{
    cursor_theme::CompositorCursorImage,
    effects::{
        EffectManifest, EffectRegistryGeneration, RegistryReloadError, TrustedEffectRegistry,
    },
    native::kms::DrmFormatModifierPair,
    render_backend::egl_gles::{EglGlesDmabufFormat, EglGlesDmabufImportAttributes},
    window_lifecycle_animation::{LifecycleRenderEvidence, LifecycleRenderFallbacks},
};

use crate::{
    egl_renderer::native_fence::{NativeFenceFunctions, NativeRenderFence},
    egl_renderer::{
        CreatedGlesContext, EglContextPriorityPolicy, EglFrameOutcome, EglInstance,
        EglOutputRenderTarget, EglSceneFrameCommit, FrameSkipReason, GlesSceneFrameStats,
        GlesSceneRenderer, OutputDamage, OutputFramebufferOrigin, choose_surfaceless_egl_config,
        create_compositor_gles_context, detect_partial_repaint_capabilities,
        load_egl_image_target_texture_2d,
    },
    egl_renderer::{EglImageGuard, GlEglImageTargetTexture2DOes},
    native_output::runtime::FrozenNativeRenderFrame,
};

use super::{
    AtomicRenderPhaseDurations, EXPLICIT_OUTPUT_SLOT_CAPACITY, OutputSlotId,
    output_slot::{AtomicRenderSlotDescriptor, RenderTargetRequest, validate_split_slot_pairing},
    screencopy_destinations::ScreencopyDestinationCache,
};

const EGL_PLATFORM_GBM_KHR: egl::Enum = 0x31d7;
const EGL_LINUX_DMA_BUF_EXT: egl::Enum = 0x3270;

// A dropped domain can fail to release its owning context during unwinding.
// Keep this evidence sticky on its render thread so the worker cannot report
// successful retirement after a failed implicit Drop.
thread_local! {
    static RENDER_DOMAIN_QUARANTINED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
pub(super) fn thread_has_quarantined_render_domain() -> bool {
    RENDER_DOMAIN_QUARANTINED.with(std::cell::Cell::get)
}

#[inline]
fn ensure_context_binding(current: bool, bind: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    if current { Ok(()) } else { bind() }
}

/// Owns the native display object for the entire EGLDisplay lifetime.
struct EglNativeDisplay {
    egl: EglInstance,
    display: egl::Display,
    render_device: Option<gbm::Device<OwnedFd>>,
    initialized: bool,
}

impl EglNativeDisplay {
    fn terminate_and_drop_device(&mut self) {
        let initialized = self.initialized;
        self.initialized = false;
        let egl = &self.egl;
        let display = self.display;
        let render_device = &mut self.render_device;
        terminate_before_release_native_device(
            initialized,
            || {
                let _ = egl.terminate(display);
            },
            || drop(render_device.take()),
        );
    }
}

impl Drop for EglNativeDisplay {
    fn drop(&mut self) {
        self.terminate_and_drop_device();
    }
}

/// EGL capability discovery precedes format selection; it retains the render
/// GBM device so the display backing cannot be dropped between these phases.
pub(super) struct AtomicRenderDomainBootstrap {
    native_display: EglNativeDisplay,
    renderable_dmabuf_formats: Vec<EglGlesDmabufFormat>,
}

/// Worker-safe setup data for constructing an EGL domain on its owning thread.
/// Initialized EGL/GL handles are deliberately absent: `egl::Context` contains
/// a raw native context pointer and is not naturally `Send`.
#[allow(dead_code, reason = "Phase 2B.2 worker bootstrap boundary")]
pub(crate) struct AtomicRenderDomainBootstrapPayload {
    pub(crate) render_device_fd: OwnedFd,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format_modifier: DrmFormatModifierPair,
    pub(crate) render_slot_descriptors: Vec<AtomicRenderSlotDescriptor>,
}

#[allow(dead_code, reason = "Phase 2B.2 worker bootstrap qualification")]
fn assert_atomic_render_domain_bootstrap_payload_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<AtomicRenderDomainBootstrapPayload>();
}

impl AtomicRenderDomainBootstrap {
    pub(super) fn new(render_device: gbm::Device<OwnedFd>) -> io::Result<Self> {
        let egl = unsafe { EglInstance::load_required() }.map_err(native_egl_io_error)?;
        let display = unsafe {
            egl.get_platform_display(
                EGL_PLATFORM_GBM_KHR,
                render_device.as_raw_mut() as egl::NativeDisplayType,
                &[egl::ATTRIB_NONE],
            )
        }
        .map_err(native_egl_io_error)?;
        let mut native_display = EglNativeDisplay {
            egl,
            display,
            render_device: Some(render_device),
            initialized: false,
        };
        native_display
            .egl
            .initialize(display)
            .map_err(native_egl_io_error)?;
        native_display.initialized = true;
        native_display
            .egl
            .bind_api(egl::OPENGL_ES_API)
            .map_err(native_egl_io_error)?;

        let extensions = native_display
            .egl
            .query_string(Some(display), egl::EXTENSIONS)
            .map_err(native_egl_io_error)?
            .to_string_lossy();
        for required in [
            "EGL_KHR_surfaceless_context",
            "EGL_KHR_image_base",
            "EGL_EXT_image_dma_buf_import",
            "EGL_EXT_image_dma_buf_import_modifiers",
        ] {
            if !extensions
                .split_ascii_whitespace()
                .any(|entry| entry == required)
            {
                return Err(io::Error::other(format!(
                    "explicit Atomic EGL/GBM requires {required}"
                )));
            }
        }

        let renderable_dmabuf_formats =
            crate::egl_renderer::dmabuf::query_egl_renderable_dmabuf_formats(
                &native_display.egl,
                display,
            );
        Ok(Self {
            native_display,
            renderable_dmabuf_formats,
        })
    }

    pub(super) fn renderable_dmabuf_formats(&self) -> &[EglGlesDmabufFormat] {
        &self.renderable_dmabuf_formats
    }

    pub(super) fn initialize_renderer(
        self,
        width: u32,
        height: u32,
        format: DrmFormatModifierPair,
    ) -> io::Result<(AtomicRenderDomain, AtomicRenderDomainInfo)> {
        self.initialize_renderer_with_yuv_policy(width, height, format, true)
    }

    pub(super) fn initialize_renderer_with_yuv_policy(
        self,
        width: u32,
        height: u32,
        format: DrmFormatModifierPair,
        allow_experimental_yuv: bool,
    ) -> io::Result<(AtomicRenderDomain, AtomicRenderDomainInfo)> {
        let display = self.native_display.display;
        let mut created_context = None;
        let setup = (|| {
            let egl = &self.native_display.egl;
            let config = choose_surfaceless_egl_config(egl, display, format.fourcc)
                .map_err(native_egl_io_error)?;
            let created_gles_context: CreatedGlesContext = create_compositor_gles_context(
                egl,
                display,
                config,
                EglContextPriorityPolicy::from_environment(),
            )
            .map_err(native_egl_io_error)?;
            let context = created_gles_context.context;
            let priority = created_gles_context.priority;
            created_context = Some(context);
            egl.make_current(display, None, None, Some(context))
                .map_err(native_egl_io_error)?;

            let image_target = load_egl_image_target_texture_2d(egl).ok_or_else(|| {
                io::Error::other("explicit Atomic EGL/GBM requires GL_OES_EGL_image")
            })?;
            let native_fence_functions =
                NativeFenceFunctions::load(egl, display).map_err(|error| {
                    io::Error::other(format!(
                        "native output fence initialization failed: {error}"
                    ))
                })?;
            crate::egl_renderer::gl_dedup::set_get_current_context(
                egl.get_proc_address("eglGetCurrentContext")
                    .map(|symbol| symbol as *const c_void),
            );
            let gl = unsafe {
                glow::Context::from_loader_function(|name| {
                    let real = egl
                        .get_proc_address(name)
                        .map(|symbol| symbol as *const c_void)
                        .unwrap_or(ptr::null());
                    crate::egl_renderer::gl_dedup::wrap(
                        name,
                        crate::egl_renderer::gl_call_count::wrap(name, real),
                    )
                })
            };
            let scene = GlesSceneRenderer::new_current(
                egl,
                width,
                height,
                Some(image_target),
                detect_partial_repaint_capabilities(egl, display, true, true, false),
                oblivion_one::cursor_theme::shared_compositor_cursor_image(),
            )
            .map_err(native_egl_io_error)?;

            #[cfg(not(feature = "vulkan-yuv"))]
            let _ = allow_experimental_yuv;
            let egl_vendor = egl
                .query_string(Some(display), egl::VENDOR)
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "unknown".to_string());
            let dmabuf_feedback =
                crate::egl_renderer::dmabuf::query_egl_dmabuf_feedback(egl, display);
            #[cfg(feature = "vulkan-yuv")]
            let dmabuf_feedback =
                if oblivion_one::render_backend::vulkan_yuv::experimental_wayland_yuv_enabled() {
                    let output_modifiers = dmabuf_feedback
                        .formats()
                        .iter()
                        .filter(|f| {
                            f.format.as_fourcc() == u32::from_le_bytes(*b"AB24")
                                && f.modifier
                                    != oblivion_one::render_backend::buffer::DrmModifier::INVALID
                        })
                        .map(|f| f.modifier.0)
                        .collect::<Vec<_>>();
                    let qualified = if allow_experimental_yuv {
                        crate::egl_renderer::dmabuf::query_egl_main_device(egl, display)
                            .and_then(|(_, dev)| {
                                crate::yuv_probe::qualify(
                                    libc::major(dev).into(),
                                    libc::minor(dev).into(),
                                    output_modifiers,
                                )
                                .ok()
                            })
                            .unwrap_or_default()
                    } else {
                        eprintln!("typhon bootstrap: recovery renderer omits experimental YUV");
                        Vec::new()
                    };
                    let pairs = qualified
                        .into_iter()
                        .map(|(fourcc, modifier)| {
                            EglGlesDmabufFormat::new(
                                oblivion_one::render_backend::buffer::DrmFormat::from_fourcc(
                                    fourcc,
                                ),
                                oblivion_one::render_backend::buffer::DrmModifier(modifier),
                            )
                        })
                        .collect::<Vec<_>>();
                    let keep = |f: &&EglGlesDmabufFormat| {
                        oblivion_one::render_backend::yuv::Yuv420Format::from_fourcc(
                            f.format.as_fourcc(),
                        )
                        .is_none()
                    };
                    eprintln!("Typhon experimental Wayland YUV pairs: {pairs:?}");
                    oblivion_one::render_backend::egl_gles::EglGlesDmabufFeedback::from_table_and_tranche_formats(
                    dmabuf_feedback.format_table_formats().iter().filter(keep).copied().chain(pairs.iter().copied()),
                    dmabuf_feedback.formats().iter().filter(keep).copied().chain(pairs.iter().copied()))
                } else {
                    dmabuf_feedback
                };

            // Capability discovery must not invalidate the renderer's
            // owning-thread EGL binding before further GL operations.
            ensure_context_binding(
                egl.get_current_context() == Some(context)
                    && egl.get_current_display() == Some(display),
                || {
                    eprintln!("typhon bootstrap: restoring EGL context after capability discovery");
                    egl.make_current(display, None, None, Some(context))
                        .map_err(native_egl_io_error)
                },
            )?;

            let (dmabuf_main_device_path, dmabuf_main_device) =
                crate::egl_renderer::dmabuf::query_egl_main_device(egl, display)
                    .map_or((None, None), |(path, device)| (Some(path), Some(device)));
            // Opt-in private allocation probe. No protocol capability or
            // client-buffer authority is inferred from this result.
            let scene = if std::env::var_os("TYPHON_RGB_PRIVATE_PROBE").as_deref()
                == Some(std::ffi::OsStr::new("1"))
            {
                let mut scene = scene;
                if let Some(device) = self.native_display.render_device.as_ref() {
                    use oblivion_one::render_backend::buffer::{BufferSize, DrmFormat, DrmModifier};
                    for candidate in self.renderable_dmabuf_formats.iter()
                        .filter(|f| f.format == DrmFormat::Argb8888
                            && f.modifier != DrmModifier::INVALID)
                        .take(16)
                    {
                        let size = BufferSize::new(128, 256).unwrap();
                        match scene.allocate_qualified_private_rgb_source(
                            &gl, egl, display, device, size, candidate.modifier,
                        ) {
                            Ok(handle) => {
                                eprintln!("Typhon private RGB probe {:#x}: passed", candidate.modifier.0);
                                scene.retire_private_rgb_qualification(&gl, &handle);
                            }
                            Err(error) => eprintln!(
                                "Typhon private RGB probe {:#x}: rejected: {error}", candidate.modifier.0
                            ),
                        }
                    }
                }
                scene
            } else {
                scene
            };
            let lifecycle_animation_available = scene.lifecycle_animation_available();
            let squash_animation_available = scene.squash_animation_available();

            Ok((
                context,
                priority,
                gl,
                scene,
                native_fence_functions,
                image_target,
                AtomicRenderDomainInfo {
                    dmabuf_feedback,
                    egl_vendor,
                    dmabuf_main_device,
                    dmabuf_main_device_path,
                    lifecycle_animation_available,
                    squash_animation_available,
                },
            ))
        })();

        match setup {
            Ok((context, priority, gl, scene, native_fence_functions, image_target, info)) => {
                priority.log_startup("atomic-egl-gbm");
                Ok((
                    AtomicRenderDomain {
                        native_display: Some(self.native_display),
                        egl_context: Some(context),
                        gl: Some(gl),
                        scene: Some(scene),
                        native_fence_functions,
                        image_target,
                        pool: None,
                        cursor_gpu_shader: None,
                        #[cfg(feature = "vulkan-cursor")]
                        cursor_vulkan_transfer: None,
                        #[cfg(feature = "vulkan-cursor")]
                        cursor_vulkan_intermediate: None,
                        pending_cursor_gpu: None,
                        screencopy_destinations: ScreencopyDestinationCache::default(),
                        width,
                        height,
                        torn_down: false,
                        teardown_quarantined: false,
                    },
                    info,
                ))
            }
            Err(error) => {
                let egl = &self.native_display.egl;
                let _ = egl.make_current(display, None, None, None);
                if let Some(context) = created_context {
                    let _ = crate::egl_renderer::destroy_gles_context(egl, display, context);
                }
                Err(error)
            }
        }
    }
}

pub(crate) struct AtomicRenderDomainInfo {
    pub(crate) dmabuf_feedback: super::EglGlesDmabufFeedback,
    pub(crate) egl_vendor: String,
    pub(crate) dmabuf_main_device: Option<u64>,
    pub(crate) dmabuf_main_device_path: Option<String>,
    pub(crate) lifecycle_animation_available: bool,
    pub(crate) squash_animation_available: bool,
}

/// Exclusive owner of EGL/GL execution state and imported output render slots.
pub(super) struct AtomicRenderDomain {
    native_display: Option<EglNativeDisplay>,
    egl_context: Option<egl::Context>,
    gl: Option<glow::Context>,
    scene: Option<GlesSceneRenderer>,
    native_fence_functions: NativeFenceFunctions,
    image_target: GlEglImageTargetTexture2DOes,
    pool: Option<AtomicRenderPool>,
    cursor_gpu_shader: Option<crate::egl_renderer::cursor_gpu::CursorGpuShader>,
    #[cfg(feature = "vulkan-cursor")]
    cursor_vulkan_transfer: Option<oblivion_one::render_backend::vulkan_yuv::cursor_transfer::VulkanCursorTransfer>,
    #[cfg(feature = "vulkan-cursor")]
    cursor_vulkan_intermediate: Option<oblivion_one::render_backend::buffer::DmabufBufferHandle>,
    pending_cursor_gpu: Option<PendingDomainCursorGpu>,
    screencopy_destinations: ScreencopyDestinationCache,
    width: u32,
    height: u32,
    torn_down: bool,
    teardown_quarantined: bool,
}

struct PendingDomainCursorGpu {
    identity: super::render_worker::CursorGpuJobIdentity,
    ticket: crate::native_output::output::cursor_gpu_pool::PendingCursorGpuImage,
    cancelled: bool,
}
impl AtomicRenderDomain {
    pub(super) fn set_scratch_residency_publisher(
        &mut self,
        publisher: Option<
            std::sync::Arc<crate::gpu_residency::AtomicEffectScratchResidencySnapshot>,
        >,
    ) {
        if let Some(scene) = self.scene.as_mut() {
            scene.set_scratch_residency_publisher(publisher);
        }
    }

    #[cfg(feature="wallpaper-runtime")]
    pub(super) fn service_wallpaper_selection(&mut self,output:u64,background:Option<(u32,u32,u32)>)->io::Result<()>{
        self.activate_context()?;
        if let (Some(scene),Some(display))=(self.scene.as_mut(),self.native_display.as_ref()){
            if let Some((width,height,refresh))=background {
                scene.service_wallpaper_background(&display.egl,display.display,output,(width,height),refresh);
            } else {
                scene.apply_wallpaper_selection(&display.egl,display.display,output);
            }
        }
        Ok(())
    }
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn service_wallpaper_pointer(
        &mut self,
        output: u64,
        sample: crate::egl_renderer::wallpaper::PointerSample,
        dispatch: crate::egl_renderer::wallpaper::PointerDispatch,
    ) {
        if let Some(scene) = self.scene.as_mut() {
            scene.service_wallpaper_pointer(output, sample, dispatch);
        }
    }

    pub(super) fn set_gpu_memory_pressure(
        &mut self,
        level: crate::gpu_residency::GpuMemoryPressure,
        now: std::time::Instant,
    ) {
        if let Some(scene) = self.scene.as_mut() {
            scene.set_gpu_memory_pressure(level, now);
        }
    }

    pub(super) fn next_scratch_maintenance_deadline(&self) -> Option<std::time::Instant> {
        self.scene
            .as_ref()
            .and_then(GlesSceneRenderer::next_scratch_maintenance_deadline)
    }

    pub(super) fn maintain_effect_scratch(&mut self, now: std::time::Instant) -> io::Result<()> {
        self.activate_context()?;
        if let Some(scene) = self.scene.as_mut() {
            #[cfg(feature = "wallpaper-runtime")]
            if let Some(display) = self.native_display.as_ref() {
                scene.maintain_wallpaper_visibility(&display.egl, display.display, now);
            }
            scene.maintain_effect_scratch(now);
        }
        Ok(())
    }

    pub(super) fn effect_scratch_residency_snapshot(
        &self,
    ) -> Option<crate::gpu_residency::EffectScratchResidencyLiveSnapshot> {
        self.scene
            .as_ref()
            .map(GlesSceneRenderer::effect_scratch_residency_snapshot)
    }

    /// All AtomicRenderDomain bindings are surfaceless. EGL's thread-local
    /// current binding is authoritative even after candidate swaps or teardown.
    /// Avoid re-entering eglMakeCurrent on the steady-state rendering path.
    pub(super) fn activate_context(&self) -> io::Result<()> {
        let native_display = self
            .native_display
            .as_ref()
            .ok_or_else(|| io::Error::other("Atomic EGL display is unavailable"))?;
        let context = self
            .egl_context
            .ok_or_else(|| io::Error::other("Atomic EGL context is unavailable"))?;
        ensure_context_binding(
            native_display.egl.get_current_context() == Some(context)
                && native_display.egl.get_current_display() == Some(native_display.display),
            || {
                native_display
                    .egl
                    .make_current(native_display.display, None, None, Some(context))
                    .map_err(native_egl_io_error)
            },
        )
    }

    pub(super) fn install_pool(
        &mut self,
        descriptors: Vec<AtomicRenderSlotDescriptor>,
        physical_pool_generation: u64,
        physical_slot_identities: &[(OutputSlotId, u64)],
    ) -> io::Result<()> {
        if self.pool.is_some() {
            return Err(io::Error::other("Atomic render pool is already installed"));
        }
        let pool_generation = physical_pool_generation;
        let render_identities = descriptors
            .iter()
            .map(|descriptor| (descriptor.id, descriptor.pool_generation))
            .collect::<Vec<_>>();
        validate_split_slot_pairing(
            physical_slot_identities,
            &render_identities,
            pool_generation,
        )?;
        // Bootstrap and output reconfiguration may cross foreign EGL/GBM
        // calls. Never import a pool into a missing or unrelated GL context.
        self.activate_context().map_err(|error| {
            io::Error::other(format!("Atomic output pool context activation failed: {error}"))
        })?;
        let native_display = self.native_display.as_ref().ok_or_else(|| {
            io::Error::other("Atomic EGL display is unavailable during pool import")
        })?;
        let gl = self.gl.as_ref().ok_or_else(|| {
            io::Error::other("Atomic GLES context is unavailable during pool import")
        })?;
        let image_target = load_egl_image_target_texture_2d(&native_display.egl)
            .ok_or_else(|| io::Error::other("explicit Atomic EGL/GBM requires GL_OES_EGL_image"))?;
        let pool = AtomicRenderPool::import_descriptors(
            descriptors,
            pool_generation,
            &native_display.egl,
            native_display.display,
            gl,
            image_target,
        )?;
        if let Err(error) = validate_split_slot_pairing(
            physical_slot_identities,
            &pool.identities(),
            pool_generation,
        ) {
            pool.teardown(gl, &native_display.egl, native_display.display);
            return Err(error);
        }
        self.pool = Some(pool);
        Ok(())
    }

    pub(super) fn rebind_pool_generation(&mut self, generation: u64) {
        if let Some(pool) = self.pool.as_mut() {
            pool.rebind_pool_generation(generation);
        }
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(super) fn pool_identities(&self) -> Vec<(OutputSlotId, u64)> {
        self.pool
            .as_ref()
            .map_or_else(Vec::new, AtomicRenderPool::identities)
    }

    pub(super) fn finish_render_work(&self) {
        if let Some(gl) = self.gl.as_ref() {
            unsafe { gl.finish() };
        }
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(super) fn lifecycle_animation_available(&self) -> bool {
        self.scene
            .as_ref()
            .is_some_and(GlesSceneRenderer::lifecycle_animation_available)
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(super) fn squash_animation_available(&self) -> bool {
        self.scene
            .as_ref()
            .is_some_and(GlesSceneRenderer::squash_animation_available)
    }

    pub(super) fn reload_trusted_effect_registry(
        &mut self,
        registry: &TrustedEffectRegistry,
        manifest: EffectManifest,
    ) -> Result<std::sync::Arc<EffectRegistryGeneration>, RegistryReloadError> {
        self.scene
            .as_mut()
            .expect("live Atomic render domain owns its scene renderer")
            .reload_trusted_effect_registry(registry, manifest)
    }

    pub(super) fn publish_material_effect_generation(
        &mut self,
        generation: &EffectRegistryGeneration,
    ) {
        self.scene
            .as_mut()
            .expect("live Atomic render domain owns its scene renderer")
            .publish_material_effect_generation(generation);
    }

    pub(super) fn publish_effect_registry_generation(
        &mut self,
        generation: EffectRegistryGeneration,
    ) -> Result<(), RegistryReloadError> {
        self.scene
            .as_mut()
            .expect("live Atomic render domain owns its scene renderer")
            .publish_effect_registry_generation(generation)
    }

    pub(super) fn set_cursor_image(&mut self, image: std::sync::Arc<CompositorCursorImage>) {
        self.scene
            .as_mut()
            .expect("live Atomic render domain owns its scene renderer")
            .set_cursor_image(image);
    }

    pub(super) fn commit_presented(
        &mut self,
        frame: EglSceneFrameCommit,
        presented_transition_damage: OutputDamage,
    ) {
        self.scene
            .as_mut()
            .expect("live Atomic render domain owns its scene renderer")
            .commit_presented(frame, presented_transition_damage);
    }

    pub(super) fn discard_rendered(&mut self, frame: EglSceneFrameCommit) {
        self.scene
            .as_mut()
            .expect("live Atomic render domain owns its scene renderer")
            .discard_rendered(frame);
    }

    pub(super) fn invalidate_presented_damage_history(&mut self) {
        self.scene
            .as_mut()
            .expect("live Atomic render domain owns its scene renderer")
            .invalidate_presented_damage_history();
    }

    pub(super) fn frame_swap_failed(&mut self) {
        self.scene
            .as_mut()
            .expect("live Atomic render domain owns its scene renderer")
            .frame_swap_failed();
    }

    pub(super) fn create_render_fence(&self) -> io::Result<NativeRenderFence> {
        let native_display = self
            .native_display
            .as_ref()
            .ok_or_else(|| io::Error::other("Atomic EGL display is unavailable"))?;
        let gl = self
            .gl
            .as_ref()
            .ok_or_else(|| io::Error::other("Atomic GLES context is unavailable"))?;
        NativeRenderFence::create(
            &native_display.egl,
            native_display.display,
            gl,
            self.native_fence_functions,
        )
        .map_err(|error| io::Error::other(format!("native render fence export failed: {error}")))
    }

    pub(super) fn render_to_slot(
        &mut self,
        target: RenderTargetRequest,
        frame_id: u64,
        frozen_frame: &mut FrozenNativeRenderFrame,
        gpu_sampling_started: &mut bool,
        phase_durations: Option<&mut AtomicRenderPhaseDurations>,
    ) -> io::Result<AtomicSlotRenderOutcome> {
        self.render_to_slot_with_rt(
            target,
            frame_id,
            frozen_frame,
            gpu_sampling_started,
            phase_durations,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_to_slot_with_rt(
        &mut self,
        target: RenderTargetRequest,
        frame_id: u64,
        frozen_frame: &mut FrozenNativeRenderFrame,
        gpu_sampling_started: &mut bool,
        mut phase_durations: Option<&mut AtomicRenderPhaseDurations>,
        rt_worker: Option<RenderRtWorker>,
    ) -> io::Result<AtomicSlotRenderOutcome> {
        scheduling_qos::set_render_rt_phase(rt_worker, RenderRtPhase::ContextActivation, frame_id);
        let context_activation_started =
            phase_durations.as_ref().map(|_| std::time::Instant::now());
        let native_display = self
            .native_display
            .as_ref()
            .ok_or_else(|| io::Error::other("Atomic EGL display is unavailable"))?;
        self.activate_context()?;
        if let (Some(durations), Some(started)) =
            (phase_durations.as_deref_mut(), context_activation_started)
        {
            durations.egl_context_activation_ns = elapsed_nanos(started);
        }

        scheduling_qos::set_render_rt_phase(rt_worker, RenderRtPhase::TargetPreparation, frame_id);
        let target_preparation_started =
            phase_durations.as_ref().map(|_| std::time::Instant::now());
        let (framebuffer, sampleable_texture) = self
            .pool
            .as_ref()
            .ok_or_else(|| io::Error::other("explicit render pool is unavailable"))?
            .render_slot_for_request(target)?;
        let primary_coverage = std::mem::take(&mut frozen_frame.primary_coverage);
        let request = frozen_frame
            .draw_request(Some(frame_id))
            .ok_or_else(|| io::Error::other("frozen render frame request already consumed"))?;
        if let (Some(durations), Some(started)) =
            (phase_durations.as_deref_mut(), target_preparation_started)
        {
            durations.render_target_preparation_ns = durations
                .render_target_preparation_ns
                .saturating_add(elapsed_nanos(started));
        }

        scheduling_qos::set_render_rt_phase(rt_worker, RenderRtPhase::SceneDraw, frame_id);
        let started = std::time::Instant::now();
        *gpu_sampling_started = true;
        let scene_drawing_started = phase_durations.as_ref().map(|_| std::time::Instant::now());
        let outcome = self
            .scene
            .as_mut()
            .ok_or_else(|| io::Error::other("Atomic scene renderer is unavailable"))?
            .draw_scene_to_target_with_coverage(
                &native_display.egl,
                native_display.display,
                EglOutputRenderTarget {
                    framebuffer,
                    sampleable_texture: Some(sampleable_texture),
                    width: self.width,
                    height: self.height,
                    buffer_age: target.buffer_age,
                    framebuffer_origin: OutputFramebufferOrigin::TopLeftScanout,
                },
                request,
                primary_coverage,
            );
        if let (Some(durations), Some(scene_started)) =
            (phase_durations.as_deref_mut(), scene_drawing_started)
        {
            durations.scene_drawing_ns = elapsed_nanos(scene_started);
        }
        let outcome = outcome.map_err(native_egl_io_error)?;
        match outcome {
            EglFrameOutcome::Rendered {
                commit,
                stats,
                lifecycle_evidence,
            } => {
                // Blit before the fence export so the frame fence covers the
                // client copies too.
                let mut screencopy_targets = std::mem::take(&mut frozen_frame.screencopy_targets);
                if commit.primary_is_complete() && !screencopy_targets.is_empty()
                    && let (Some(gl), Some(scene)) = (self.gl.as_ref(), self.scene.as_mut())
                {
                    scheduling_qos::set_render_rt_phase(
                        rt_worker,
                        RenderRtPhase::Screencopy,
                        frame_id,
                    );
                    // The cursor goes into the copies only; the output keeps
                    // showing it wherever it already is.
                    self.screencopy_destinations.blit_targets(
                        &native_display.egl,
                        native_display.display,
                        gl,
                        self.image_target,
                        framebuffer,
                        (self.width, self.height),
                        &mut screencopy_targets,
                        |destination, region| scene.draw_capture_cursor(destination, region),
                    );
                }
                // A copy whose blit failed goes back to the frozen frame, so
                // settlement restages it for the next frame (bounded) rather
                // than failing it: xdg-desktop-portal-hyprland stops its
                // stream on the first `failed`.
                let (blitted, unblitted): (Vec<_>, Vec<_>) = screencopy_targets
                    .into_iter()
                    .partition(|target| target.is_blitted());
                let mut screencopy_targets = blitted;
                frozen_frame.screencopy_targets = unblitted;
                self.scene
                    .as_mut()
                    .expect("live Atomic render domain owns its scene renderer")
                    .trace_render_fence_export_begin();
                scheduling_qos::set_render_rt_phase(
                    rt_worker,
                    RenderRtPhase::FenceExport,
                    frame_id,
                );
                let fence_started = phase_durations.as_ref().map(|_| std::time::Instant::now());
                let fence_result = self.create_render_fence();
                if let (Some(durations), Some(started)) =
                    (phase_durations.as_deref_mut(), fence_started)
                {
                    durations.native_render_fence_export_ns = elapsed_nanos(started);
                }
                self.scene
                    .as_mut()
                    .expect("live Atomic render domain owns its scene renderer")
                    .trace_render_fence_export_end();
                let fence = fence_result?;
                // The reactor reports these once the frame is presented; the
                // render thread never waits on the fence.
                for target in &mut screencopy_targets {
                    match fence.duplicate_completion_fd() {
                        Ok(completion) => target.note_rendered(frame_id, completion),
                        Err(error) => eprintln!("screencopy fence duplication failed: {error}"),
                    }
                }
                drop(screencopy_targets);
                Ok(AtomicSlotRenderOutcome::Rendered(Box::new(
                    AtomicRenderedFrameParts {
                        slot: target.slot,
                        scene_commit: commit,
                        render_fence: fence,
                        stats,
                        lifecycle_evidence,
                        render_us: elapsed_micros(started),
                    },
                )))
            }
            EglFrameOutcome::Skipped { reason, .. } => {
                *gpu_sampling_started = false;
                Ok(AtomicSlotRenderOutcome::Skipped {
                    slot: target.slot,
                    reason,
                    render_us: elapsed_micros(started),
                })
            }
            EglFrameOutcome::LifecycleFallback { fallbacks, .. } => {
                Ok(AtomicSlotRenderOutcome::LifecycleFallback {
                    fallbacks,
                    render_us: elapsed_micros(started),
                })
            }
        }
    }

    /// Owns the context for cursor normalization; no GL handle crosses the
    /// worker boundary. The returned ticket owns GPU completion resources.
    pub(super) fn service_cursor_gpu(&mut self, command: super::render_worker::CursorGpuWorkerCommand)
        -> io::Result<super::render_worker::CursorGpuWorkerOutcome> {
        use super::render_worker::{CursorGpuWorkerCommand as Command, CursorGpuWorkerOutcome as Outcome};
        let identity=match command {
            Command::Submit {identity,reservation,source}=>{
                if self.pending_cursor_gpu.is_some(){return Err(io::Error::from(io::ErrorKind::WouldBlock));}
                if source.key!=identity.key{return Err(io::Error::other("cursor GPU source identity mismatch"));}
                let ticket=self.render_cursor_gpu(reservation,source)?;
                self.pending_cursor_gpu=Some(PendingDomainCursorGpu{identity,ticket,cancelled:false});
                identity
            },
            Command::Drain {identity}=>{
                if self.pending_cursor_gpu.as_ref().is_none_or(|p|p.identity != identity) {
                    return Err(io::Error::other("stale GPU cursor drain"));
                }
                let pending = self.pending_cursor_gpu.take().unwrap();
                // On context activation failure Drop quarantines unproven
                // storage. No stale pending identity survives a terminal ACK.
                self.drain_cursor_ticket(pending.ticket)?;
                return Ok(Outcome::Cancelled);
            }
            Command::Poll {identity,cancel}=>{
                let pending=self.pending_cursor_gpu.as_mut().ok_or_else(||io::Error::other("no pending GPU cursor"))?;
                if pending.identity!=identity{return Err(io::Error::other("stale GPU cursor completion request"));}
                pending.cancelled|=cancel;
                identity
            }
        };
        let pending=self.pending_cursor_gpu.as_mut().unwrap();
        debug_assert_eq!(pending.identity,identity);
        match pending.ticket.try_finish() {
            Ok(None)=>match pending.ticket.completion_fd().try_clone_to_owned() {
                Ok(fence)=>Ok(Outcome::Pending {fence}),
                Err(error)=>{
                    let pending = self.pending_cursor_gpu.take().unwrap();
                    self.drain_cursor_ticket(pending.ticket)?;
                    Err(error)
                }
            },
            Ok(Some(prepared))=>{
                let cancelled=self.pending_cursor_gpu.take().unwrap().cancelled;
                if cancelled{drop(prepared);Ok(Outcome::Cancelled)}else{Ok(Outcome::Ready(prepared))}
            },
            Err(error)=>{
                let pending = self.pending_cursor_gpu.take().unwrap();
                // On context activation failure Drop quarantines unproven
                // storage. No stale pending identity survives a terminal ACK.
                self.drain_cursor_ticket(pending.ticket)?;
                Err(error)
            }
        }
    }
    /// A separate, lazily initialized transfer lane on the owning render
    /// worker. Do not instantiate it for ordinary GLES cursor uploads.
    #[cfg(feature = "vulkan-cursor")]
    pub(super) fn ensure_cursor_vulkan_transfer(&mut self) -> io::Result<()> {
        use std::os::{fd::AsFd, unix::fs::MetadataExt};
        use oblivion_one::render_backend::vulkan_yuv::cursor_transfer::VulkanCursorTransfer;
        if self.cursor_vulkan_transfer.is_none() {
            let device = self.native_display.as_ref()
                .and_then(|display| display.render_device.as_ref())
                .ok_or_else(|| io::Error::other("cursor Vulkan render device unavailable"))?;
            let file = std::fs::File::from(device.as_fd().try_clone_to_owned()?);
            let node = file.metadata()?.rdev();
            self.cursor_vulkan_transfer = Some(VulkanCursorTransfer::new(
                libc::major(node).into(), libc::minor(node).into()
            ).map_err(native_egl_io_error)?);
        }
        Ok(())
    }

    fn drain_cursor_ticket(&mut self, ticket: crate::native_output::output::cursor_gpu_pool::PendingCursorGpuImage) -> io::Result<()> {
        self.activate_context()?;
        self.finish_render_work();
        #[cfg(feature = "vulkan-cursor")]
        if ticket.uses_vulkan() {
            self.cursor_vulkan_transfer.as_mut()
                .ok_or_else(|| io::Error::other("cursor Vulkan backend disappeared"))?
                .drain(5_000_000_000).map_err(native_egl_io_error)?;
        }
        // Only the appropriate GPU execution domain can prove retirement.
        // On any error the ticket's Drop quarantines unproven resources.
        ticket.discard_after_renderer_quiescence();
        Ok(())
    }

    #[cfg(feature = "vulkan-cursor")]
    fn reserve_cursor_vulkan_intermediate(
        &mut self, size: oblivion_one::render_backend::buffer::BufferSize,
    ) -> io::Result<oblivion_one::render_backend::buffer::DmabufBufferHandle> {
        use oblivion_one::render_backend::buffer::{DmabufBufferHandle,DmabufPlane,DmabufPlaneDescriptor,DrmFormat,DrmModifier};
        self.ensure_cursor_vulkan_transfer()?;
        let backend=self.cursor_vulkan_transfer.as_mut().unwrap();
        if !backend.reap().map_err(native_egl_io_error)? {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        if let Some(buffer)=self.cursor_vulkan_intermediate.as_ref().filter(|b|b.size()==size) {
            return Ok(buffer.clone());
        }
        let display=self.native_display.as_ref().ok_or_else(||io::Error::other("missing EGL display"))?;
        let device=display.render_device.as_ref().ok_or_else(||io::Error::other("missing cursor render device"))?;
        let candidates=crate::egl_renderer::dmabuf::query_egl_renderable_dmabuf_formats(&display.egl,display.display);
        for format in candidates {
            if format.format!=DrmFormat::Argb8888 || !backend.source_modifier_supported(format.modifier) {continue;}
            let Ok(bo)=device.create_buffer_object_with_modifiers2::<()>(
                size.width,size.height,gbm::Format::Argb8888,std::iter::once(gbm::Modifier::from(format.modifier.0)),
                gbm::BufferObjectFlags::RENDERING) else {continue;};
            if bo.plane_count()!=1 || bo.width()!=size.width || bo.height()!=size.height
                || bo.format()!=gbm::Format::Argb8888 || u64::from(bo.modifier())!=format.modifier.0 {continue;}
            let Ok(fd)=bo.fd_for_plane(0) else {continue;};
            let buffer=DmabufBufferHandle::new(size,DrmFormat::Argb8888,vec![DmabufPlane::new(fd,DmabufPlaneDescriptor{
                plane_index:0,offset:bo.offset(0),stride:bo.stride_for_plane(0),modifier:DrmModifier(u64::from(bo.modifier()))
            })]).map_err(|error|io::Error::other(format!("invalid cursor intermediate: {error:?}")))?;
            self.cursor_vulkan_intermediate=Some(buffer.clone());
            return Ok(buffer);
        }
        Err(io::Error::other("no common renderable EGL/Vulkan ARGB cursor modifier"))
    }

    #[cfg(feature = "vulkan-cursor")]
    fn render_cursor_vulkan(
        &mut self,
        reservation: crate::native_output::output::cursor_gpu_pool::CursorGpuReservation,
        source: crate::native_output::output::cursor_gpu_pool::CursorGpuSource,
    ) -> io::Result<crate::native_output::output::cursor_gpu_pool::PendingCursorGpuImage> {
        use std::os::fd::AsFd;
        use oblivion_one::render_backend::vulkan_yuv::cursor_transfer::{CursorTransferCompletion,CursorTransferError};
        let intermediate=self.reserve_cursor_vulkan_intermediate(reservation.destination().size())?;
        let display=self.native_display.as_ref().ok_or_else(||io::Error::other("missing EGL display"))?;
        let gl=self.gl.as_ref().ok_or_else(||io::Error::other("missing GLES context"))?;
        let backend=self.cursor_vulkan_transfer.as_mut().unwrap();
        let shader=&mut self.cursor_gpu_shader;
        reservation.render_vulkan_with(source,intermediate,|source,intermediate,destination|{
            let acquire=crate::egl_renderer::cursor_gpu::normalize_cursor_intermediate(
                &display.egl,display.display,gl,self.image_target,self.native_fence_functions,shader,
                source.plan,&source.buffer,intermediate,source.acquire.as_fd()
            ).map_err(|error|CursorTransferError::Rejected(error.to_string()))?;
            let dependency=match acquire.try_clone(){
                Ok(fd)=>fd,
                Err(error)=>{
                    unsafe{gl.finish();}
                    return Err(CursorTransferError::Rejected(error.to_string()));
                }
            };
            match backend.submit(intermediate,destination,Some(dependency),None){
                Ok(CursorTransferCompletion::SyncFile(fence))=>Ok(fence),
                // Vulkan explicitly returned an already-signaled payload;
                // its prerequisite EGL fence is now also a valid real FD.
                Ok(CursorTransferCompletion::AlreadySignaled)=>Ok(acquire),
                Ok(CursorTransferCompletion::PollRequired)=>{
                    backend.drain(5_000_000_000)?;
                    Ok(acquire)
                },
                Err(CursorTransferError::Rejected(message))=>{
                    // Vulkan did not submit. Still retire the GLES read/write
                    // before returning the client lease and reusable backing.
                    unsafe{gl.finish();}
                    Err(CursorTransferError::Rejected(message))
                },
                Err(error)=>Err(error),
            }
        })
    }

    pub(super) fn render_cursor_gpu(
        &mut self,
        reservation: crate::native_output::output::cursor_gpu_pool::CursorGpuReservation,
        source: crate::native_output::output::cursor_gpu_pool::CursorGpuSource,
    ) -> io::Result<crate::native_output::output::cursor_gpu_pool::PendingCursorGpuImage> {
        self.activate_context()?;
        #[cfg(feature = "vulkan-cursor")]
        if reservation.kind()==crate::native_output::output::cursor_gpu_pool::CursorGpuBackingKind::Vulkan {
            return self.render_cursor_vulkan(reservation,source);
        }
        let display = self.native_display.as_ref().ok_or_else(|| io::Error::other("cursor GPU display unavailable"))?;
        let gl = self.gl.as_ref().ok_or_else(|| io::Error::other("cursor GPU context unavailable"))?;
        reservation.render(source, &display.egl, display.display, gl, self.image_target, self.native_fence_functions, &mut self.cursor_gpu_shader)
    }

    pub(super) fn capture_scene(
        &mut self,
        frozen_frame: &mut FrozenNativeRenderFrame,
    ) -> io::Result<Vec<u8>> {
        let native_display = self
            .native_display
            .as_ref()
            .ok_or_else(|| io::Error::other("Atomic EGL display is unavailable"))?;
        self.activate_context()?;
        let include_cursor = frozen_frame.capture_cursor();
        let request = frozen_frame
            .draw_request(None)
            .ok_or_else(|| io::Error::other("frozen capture frame request already consumed"))?;
        self.scene
            .as_mut()
            .ok_or_else(|| io::Error::other("Atomic scene renderer is unavailable"))?
            .capture_scene(
                &native_display.egl,
                native_display.display,
                request,
                OutputFramebufferOrigin::TopLeftScanout,
                include_cursor,
            )
            .map_err(native_egl_io_error)
    }

    pub(super) fn capture_window_dmabuf(
        &mut self,
        frozen_frame: &mut FrozenNativeRenderFrame,
        target: &crate::native_output::screen_capture::WindowCaptureDmabuf,
    ) -> io::Result<()> {
        self.activate_context()?;
        let display = self
            .native_display
            .as_ref()
            .ok_or_else(|| io::Error::other("capture display unavailable"))?;
        let gl = self
            .gl
            .as_ref()
            .ok_or_else(|| io::Error::other("capture GL context unavailable"))?;
        let request = frozen_frame
            .draw_request(None)
            .ok_or_else(|| io::Error::other("capture request already consumed"))?;
        let size = target.buffer.size();
        if (request.width, request.height) != (size.width, size.height) {
            return Err(io::Error::other("window capture buffer size changed"));
        }
        let framebuffer = self.screencopy_destinations.import_target(
            &display.egl,
            display.display,
            gl,
            self.image_target,
            &target.buffer,
            &target.identity,
        )?;
        let result = self
            .scene
            .as_mut()
            .ok_or_else(|| io::Error::other("capture renderer unavailable"))?
            .capture_window_to_framebuffer(&display.egl, display.display, request, framebuffer)
            .map_err(native_egl_io_error);
        // The private worker capture completion is the protocol release proof.
        // Unlike read_pixels, blit is asynchronous: finish before ready or
        // releasing the frozen scene, including on a partial failure.
        self.finish_render_work();
        result
    }

    pub(super) fn teardown(&mut self) -> bool {
        if self.torn_down {
            return !self.teardown_quarantined;
        }
        if let (Some(native_display), Some(context)) =
            (self.native_display.as_ref(), self.egl_context)
        {
            let context_bound = native_display.egl.make_current(
                native_display.display, None, None, Some(context)
            ).is_ok();
            if !context_bound {
                eprintln!("typhon teardown: cannot bind owning EGL context; quarantining render domain until process exit");
                // GL names belong to the lost context. Do not call GL or
                // destroy the display backing while GPU ownership is unproven.
                std::mem::forget(self.scene.take());
                std::mem::forget(self.pool.take());
                std::mem::forget(self.cursor_gpu_shader.take());
                std::mem::forget(std::mem::take(&mut self.screencopy_destinations));
                std::mem::forget(self.pending_cursor_gpu.take());
                #[cfg(feature = "vulkan-cursor")]
                {
                    std::mem::forget(self.cursor_vulkan_transfer.take());
                    std::mem::forget(self.cursor_vulkan_intermediate.take());
                }
                std::mem::forget(self.gl.take());
                std::mem::forget(self.native_display.take());
                self.egl_context = None;
                self.torn_down = true;
                self.teardown_quarantined = true;
                RENDER_DOMAIN_QUARANTINED.with(|state| state.set(true));
                return false;
            }
            if context_bound {
                self.finish_render_work();
                if let Some(pending)=self.pending_cursor_gpu.take(){
                    #[cfg(feature = "vulkan-cursor")]
                    let completed = !pending.ticket.uses_vulkan() ||
                        self.cursor_vulkan_transfer.as_mut().is_some_and(|backend|backend.drain(5_000_000_000).is_ok());
                    #[cfg(not(feature = "vulkan-cursor"))]
                    let completed = true;
                    if completed {pending.ticket.discard_after_renderer_quiescence();}
                    // Otherwise Drop retains unproven resources.
                }
            }
            if let Some(gl) = self.gl.as_ref() {
                if let Some(shader) = self.cursor_gpu_shader.take() { shader.destroy(gl); }
                self.screencopy_destinations.teardown(
                    gl,
                    &native_display.egl,
                    native_display.display,
                );
            }
            if let (Some(pool), Some(gl)) = (self.pool.take(), self.gl.as_ref()) {
                pool.teardown(gl, &native_display.egl, native_display.display);
            }
            drop(self.scene.take());
            let _ = native_display
                .egl
                .make_current(native_display.display, None, None, None);
            let _ = crate::egl_renderer::destroy_gles_context(
                &native_display.egl,
                native_display.display,
                context,
            );
            self.egl_context = None;
        }
        #[cfg(feature = "vulkan-cursor")]
        drop(self.cursor_vulkan_transfer.take());
        #[cfg(feature = "vulkan-cursor")]
        drop(self.cursor_vulkan_intermediate.take());
        drop(self.gl.take());
        if let Some(mut native_display) = self.native_display.take() {
            native_display.terminate_and_drop_device();
        }
        self.torn_down = true;
        true
    }
}

impl Drop for AtomicRenderDomain {
    fn drop(&mut self) {
        self.teardown();
    }
}

struct AtomicRenderPool {
    slots: [AtomicRenderSlot; EXPLICIT_OUTPUT_SLOT_CAPACITY],
    pool_generation: u64,
}

impl AtomicRenderPool {
    fn import_descriptors(
        descriptors: Vec<AtomicRenderSlotDescriptor>,
        pool_generation: u64,
        egl: &EglInstance,
        display: egl::Display,
        gl: &glow::Context,
        image_target: GlEglImageTargetTexture2DOes,
    ) -> io::Result<Self> {
        let identities = descriptors
            .iter()
            .map(|descriptor| (descriptor.id, descriptor.pool_generation))
            .collect::<Vec<_>>();
        validate_render_slot_identities(&identities, pool_generation)?;
        let mut slots = Vec::with_capacity(EXPLICIT_OUTPUT_SLOT_CAPACITY);
        for descriptor in descriptors {
            match AtomicRenderSlot::import(descriptor, egl, display, gl, image_target) {
                Ok(slot) => slots.push(slot),
                Err(error) => {
                    Self::teardown_partial(&slots, gl, egl, display);
                    return Err(error);
                }
            }
        }
        let slots: [AtomicRenderSlot; EXPLICIT_OUTPUT_SLOT_CAPACITY] = match slots.try_into() {
            Ok(slots) => slots,
            Err(slots) => {
                Self::teardown_partial(&slots, gl, egl, display);
                return Err(io::Error::other(
                    "explicit render pool did not construct 3 slots",
                ));
            }
        };
        Ok(Self {
            slots,
            pool_generation,
        })
    }

    fn render_slot_for_request(
        &self,
        request: RenderTargetRequest,
    ) -> io::Result<(glow::Framebuffer, glow::Texture)> {
        if request.pool_generation != self.pool_generation {
            return Err(io::Error::other(
                "render target request belongs to a different pool generation",
            ));
        }
        let slot = self
            .slots
            .iter()
            .find(|slot| slot.id == request.slot)
            .filter(|slot| slot.pool_generation == request.pool_generation)
            .ok_or_else(|| {
                io::Error::other("explicit render slot does not match target request")
            })?;
        Ok((slot.gl_framebuffer, slot.texture))
    }

    fn identities(&self) -> Vec<(OutputSlotId, u64)> {
        self.slots
            .iter()
            .map(|slot| (slot.id, slot.pool_generation))
            .collect()
    }

    fn rebind_pool_generation(&mut self, generation: u64) {
        self.pool_generation = generation;
        for slot in &mut self.slots {
            slot.pool_generation = generation;
        }
    }

    fn teardown(self, gl: &glow::Context, egl: &EglInstance, display: egl::Display) {
        Self::teardown_partial(&self.slots, gl, egl, display);
        drop(self);
    }

    fn teardown_partial(
        slots: &[AtomicRenderSlot],
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
    ) {
        teardown_render_slot_resources(
            slots,
            |slot| unsafe {
                gl.delete_framebuffer(slot.gl_framebuffer);
                if let Some(renderbuffer) = slot.renderbuffer {
                    gl.delete_renderbuffer(renderbuffer);
                }
                gl.delete_texture(slot.texture);
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::FramebufferObject,
                    None,
                );
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::GlTextureObject,
                    None,
                );
            },
            |slot| {
                let _ = egl.destroy_image(display, slot.egl_image);
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::ImportedEglImageView,
                    None,
                );
            },
        );
    }
}

fn teardown_render_slot_resources<T>(
    slots: &[T],
    mut delete_gl_resources: impl FnMut(&T),
    mut destroy_egl_images: impl FnMut(&T),
) {
    for slot in slots {
        delete_gl_resources(slot);
    }
    for slot in slots {
        destroy_egl_images(slot);
    }
}

type GlEglImageTargetRenderbufferStorageOes = unsafe extern "system" fn(u32, *mut std::ffi::c_void);

fn load_egl_image_target_renderbuffer_storage(
    egl: &EglInstance,
) -> Option<GlEglImageTargetRenderbufferStorageOes> {
    let symbol = egl.get_proc_address("glEGLImageTargetRenderbufferStorageOES")?;
    Some(unsafe {
        std::mem::transmute::<extern "system" fn(), GlEglImageTargetRenderbufferStorageOes>(symbol)
    })
}

struct AtomicRenderSlot {
    id: OutputSlotId,
    pool_generation: u64,
    egl_image: egl::Image,
    texture: glow::Texture,
    renderbuffer: Option<glow::Renderbuffer>,
    gl_framebuffer: glow::Framebuffer,
}

impl AtomicRenderSlot {
    fn import(
        descriptor: AtomicRenderSlotDescriptor,
        egl: &EglInstance,
        display: egl::Display,
        gl: &glow::Context,
        image_target: GlEglImageTargetTexture2DOes,
    ) -> io::Result<Self> {
        let AtomicRenderSlotDescriptor {
            id,
            pool_generation,
            buffer,
        } = descriptor;
        let attributes = EglGlesDmabufImportAttributes::from_handle(&buffer)
            .map_err(|error| io::Error::other(format!("invalid EGL output import: {error:?}")))?;
        let no_context = unsafe { egl::Context::from_ptr(egl::NO_CONTEXT) };
        let null_buffer = unsafe { egl::ClientBuffer::from_ptr(ptr::null_mut()) };
        let image = egl
            .create_image(
                display,
                no_context,
                EGL_LINUX_DMA_BUF_EXT,
                null_buffer,
                attributes.as_slice(),
            )
            .map_err(|error| {
                io::Error::other(format!("EGL output image import failed: {error}"))
            })?;
        let image_guard = EglImageGuard::new(image, |image| {
            let _ = egl.destroy_image(display, image);
        });

        let texture = unsafe {
            gl.create_texture().map_err(|error| {
                io::Error::other(format!(
                    "Atomic output slot {id:?} texture creation failed: {error}; EGL context present={}, display current={}, GL error=0x{:04x}",
                    egl.get_current_context().is_some(),
                    egl.get_current_display() == Some(display),
                    gl.get_error(),
                ))
            })?
        };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::GlTextureObject,
            None,
        );
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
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
            image_target(glow::TEXTURE_2D, image_guard.image().as_ptr());
            if gl.get_error() != glow::NO_ERROR {
                gl.delete_texture(texture);
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::GlTextureObject,
                    None,
                );
                return Err(io::Error::other(
                    "glEGLImageTargetTexture2DOES failed for explicit output BO",
                ));
            }
        }
        let framebuffer = match unsafe { gl.create_framebuffer() } {
            Ok(framebuffer) => framebuffer,
            Err(error) => {
                unsafe { gl.delete_texture(texture) };
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::GlTextureObject,
                    None,
                );
                return Err(io::Error::other(error));
            }
        };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::FramebufferObject,
            None,
        );
        let mut renderbuffer = None;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let mut fbo_status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if fbo_status != glow::FRAMEBUFFER_COMPLETE
                && let Some(rbo_target) = load_egl_image_target_renderbuffer_storage(egl)
                && let Ok(rbo) = gl.create_renderbuffer()
            {
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    None,
                    0,
                );
                gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rbo));
                while gl.get_error() != glow::NO_ERROR {}
                rbo_target(glow::RENDERBUFFER, image_guard.image().as_ptr());
                if gl.get_error() == glow::NO_ERROR {
                    gl.framebuffer_renderbuffer(
                        glow::FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::RENDERBUFFER,
                        Some(rbo),
                    );
                    fbo_status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
                }
                gl.bind_renderbuffer(glow::RENDERBUFFER, None);
                if fbo_status == glow::FRAMEBUFFER_COMPLETE {
                    renderbuffer = Some(rbo);
                } else {
                    gl.delete_renderbuffer(rbo);
                }
            }
            if fbo_status != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(framebuffer);
                gl.delete_texture(texture);
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::FramebufferObject,
                    None,
                );
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::GlTextureObject,
                    None,
                );
                return Err(io::Error::other(format!(
                    "explicit output FBO is incomplete (status=0x{fbo_status:04x})"
                )));
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        Ok(Self {
            id,
            pool_generation,
            egl_image: image_guard.disarm(),
            texture,
            renderbuffer,
            gl_framebuffer: framebuffer,
        })
    }
}

fn validate_render_slot_identities(
    identities: &[(OutputSlotId, u64)],
    pool_generation: u64,
) -> io::Result<()> {
    if identities.len() != EXPLICIT_OUTPUT_SLOT_CAPACITY {
        return Err(io::Error::other(
            "explicit render pool has the wrong slot count",
        ));
    }
    let mut ids = std::collections::HashSet::with_capacity(identities.len());
    for (id, generation) in identities {
        if *generation != pool_generation || !ids.insert(id.get()) {
            return Err(io::Error::other(
                "explicit render pool has invalid slot identity",
            ));
        }
    }
    Ok(())
}

pub(crate) enum AtomicSlotRenderOutcome {
    Rendered(Box<AtomicRenderedFrameParts>),
    Skipped {
        slot: OutputSlotId,
        reason: FrameSkipReason,
        render_us: u64,
    },
    LifecycleFallback {
        fallbacks: LifecycleRenderFallbacks,
        render_us: u64,
    },
}

pub(crate) struct AtomicRenderedFrameParts {
    pub(crate) slot: OutputSlotId,
    pub(crate) scene_commit: EglSceneFrameCommit,
    pub(crate) render_fence: NativeRenderFence,
    pub(crate) stats: GlesSceneFrameStats,
    pub(crate) lifecycle_evidence: LifecycleRenderEvidence,
    pub(crate) render_us: u64,
}

fn native_egl_io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn elapsed_nanos(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn elapsed_micros(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn terminate_before_release_native_device(
    display_initialized: bool,
    terminate_display: impl FnOnce(),
    release_render_device: impl FnOnce(),
) {
    if display_initialized {
        terminate_display();
    }
    release_render_device();
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::{
        AtomicRenderDomainBootstrapPayload, teardown_render_slot_resources,
        terminate_before_release_native_device,
    };

    #[test]
    fn context_binding_skips_redundant_calls_and_preserves_errors() {
        use super::ensure_context_binding;
        let mut binds = 0;
        ensure_context_binding(true, || {
            binds += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(binds, 0);
        ensure_context_binding(false, || {
            binds += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(binds, 1);
        assert!(
            ensure_context_binding(false, || Err(std::io::Error::other("context lost"))).is_err()
        );
    }

    #[test]
    fn render_domain_worker_bootstrap_payload_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<AtomicRenderDomainBootstrapPayload>();
    }

    #[test]
    fn native_gbm_device_is_released_after_egl_display_termination() {
        let events = RefCell::new(Vec::new());
        terminate_before_release_native_device(
            true,
            || events.borrow_mut().push("terminate EGLDisplay"),
            || events.borrow_mut().push("drop render GBM device"),
        );
        assert_eq!(
            events.into_inner(),
            ["terminate EGLDisplay", "drop render GBM device"]
        );
    }

    #[test]
    fn imported_slot_gl_objects_are_deleted_before_egl_images() {
        let events = RefCell::new(Vec::new());
        teardown_render_slot_resources(
            &[0, 1],
            |slot| {
                events.borrow_mut().push(format!("framebuffer-{slot}"));
                events.borrow_mut().push(format!("texture-{slot}"));
            },
            |slot| events.borrow_mut().push(format!("image-{slot}")),
        );
        assert_eq!(
            events.into_inner(),
            [
                "framebuffer-0",
                "texture-0",
                "framebuffer-1",
                "texture-1",
                "image-0",
                "image-1",
            ]
        );
    }
}
