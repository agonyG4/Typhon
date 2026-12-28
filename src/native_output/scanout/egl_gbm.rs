use super::*;
use crate::egl_renderer::OutputFramebufferOrigin;
use crate::egl_renderer::{
    CreatedGlesContext, EglContextPriorityPolicy, create_compositor_gles_context,
};
use crate::native_output::runtime::FrozenNativeRenderFrame;
use oblivion_one::native::kms::KmsBackendKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativePageFlipBuffers<T> {
    pub(crate) current: Option<T>,
    pub(crate) ready: Option<T>,
    pub(crate) pending: Option<T>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativePageFlipBufferSlot {
    Current,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativePageFlipRecovery {
    pub(crate) slot: NativePageFlipBufferSlot,
    pub(crate) framebuffer_id: u32,
}

impl<T> Default for NativePageFlipBuffers<T> {
    fn default() -> Self {
        Self {
            current: None,
            ready: None,
            pending: None,
        }
    }
}

impl<T> NativePageFlipBuffers<T> {
    pub(crate) fn set_ready(&mut self, buffer: T) {
        self.ready = Some(buffer);
    }

    pub(crate) fn ready_or_current(&self) -> Option<&T> {
        self.ready.as_ref().or(self.current.as_ref())
    }

    pub(crate) fn finish_initial_scanout(&mut self) {
        if let Some(buffer) = self.ready.take() {
            self.current = Some(buffer);
        }
    }

    pub(crate) fn take_ready(&mut self) -> Option<T> {
        self.ready.take()
    }

    pub(crate) fn restore_ready(&mut self, buffer: T) {
        self.ready = Some(buffer);
    }

    pub(crate) fn set_pending(&mut self, buffer: T) {
        self.pending = Some(buffer);
    }

    pub(crate) fn complete_page_flip(&mut self) -> bool {
        let Some(buffer) = self.pending.take() else {
            return false;
        };
        self.current = Some(buffer);
        true
    }

    pub(crate) fn prepare_session_recovery(
        &self,
        framebuffer_id: impl Fn(&T) -> u32,
    ) -> io::Result<NativePageFlipRecovery> {
        let (slot, buffer) = if let Some(buffer) = self.ready.as_ref() {
            (NativePageFlipBufferSlot::Ready, buffer)
        } else if let Some(buffer) = self.current.as_ref() {
            (NativePageFlipBufferSlot::Current, buffer)
        } else {
            return Err(io::Error::other(
                "native pageflip recovery has no current or ready buffer",
            ));
        };
        let framebuffer_id = framebuffer_id(buffer);
        if framebuffer_id == 0 {
            return Err(io::Error::other(
                "native pageflip recovery framebuffer ID is zero",
            ));
        }
        Ok(NativePageFlipRecovery {
            slot,
            framebuffer_id,
        })
    }

    pub(crate) fn complete_session_recovery(
        &mut self,
        recovery: NativePageFlipRecovery,
        framebuffer_id: impl Fn(&T) -> u32,
    ) -> io::Result<()> {
        let selected = match recovery.slot {
            NativePageFlipBufferSlot::Current => self.current.as_ref(),
            NativePageFlipBufferSlot::Ready => self.ready.as_ref(),
        };
        if selected.map(&framebuffer_id) != Some(recovery.framebuffer_id) {
            return Err(io::Error::other(
                "native pageflip recovery buffer changed before completion",
            ));
        }
        if recovery.slot == NativePageFlipBufferSlot::Ready {
            self.current = self.ready.take();
        }
        self.pending = None;
        Ok(())
    }

    pub(crate) fn quarantine_pending_for_session_suspend(&mut self) {
        // The pending buffer remains locked until a synchronous recovery modeset
        // proves that the old scanout reference has been replaced.
    }
}

#[cfg(test)]
mod session_buffer_tests {
    use super::NativePageFlipBuffers;

    #[test]
    fn suspend_retains_pending_buffer_until_recovery_modeset() {
        let mut buffers = NativePageFlipBuffers {
            current: Some(1),
            ready: None,
            pending: Some(2),
        };

        buffers.quarantine_pending_for_session_suspend();
        assert_eq!(buffers.pending.as_ref(), Some(&2));
        let recovery = buffers
            .prepare_session_recovery(|buffer| *buffer)
            .expect("current buffer should be selected for recovery");
        buffers
            .complete_session_recovery(recovery, |buffer| *buffer)
            .expect("recovery should retire the pending buffer");
        assert!(buffers.pending.is_none());
    }

    #[test]
    fn session_recovery_promotes_the_selected_ready_buffer_to_current() {
        let mut buffers = NativePageFlipBuffers {
            current: Some(10),
            ready: Some(20),
            pending: Some(30),
        };

        let recovery = buffers
            .prepare_session_recovery(|buffer| *buffer)
            .expect("ready buffer should be selected for recovery");
        assert_eq!(recovery.framebuffer_id, 20);

        buffers
            .complete_session_recovery(recovery, |buffer| *buffer)
            .expect("selected ready buffer should become current");

        assert_eq!(buffers.current, Some(20));
        assert_eq!(buffers.ready, None);
        assert_eq!(buffers.pending, None);
        assert_eq!(buffers.take_ready(), None);
    }

    #[test]
    fn session_recovery_keeps_the_selected_current_buffer_current() {
        let mut buffers = NativePageFlipBuffers {
            current: Some(10),
            ready: None,
            pending: Some(30),
        };

        let recovery = buffers
            .prepare_session_recovery(|buffer| *buffer)
            .expect("current buffer should be selected for recovery");
        assert_eq!(recovery.framebuffer_id, 10);

        buffers
            .complete_session_recovery(recovery, |buffer| *buffer)
            .expect("selected current buffer should remain current");

        assert_eq!(buffers.current, Some(10));
        assert_eq!(buffers.ready, None);
        assert_eq!(buffers.pending, None);
    }

    #[test]
    fn session_recovery_rejects_a_different_ready_buffer_after_preparation() {
        let mut buffers = NativePageFlipBuffers {
            current: Some(10),
            ready: Some(20),
            pending: Some(30),
        };

        let recovery = buffers
            .prepare_session_recovery(|buffer| *buffer)
            .expect("ready buffer should be selected for recovery");
        buffers.ready = Some(40);

        assert!(
            buffers
                .complete_session_recovery(recovery, |buffer| *buffer)
                .is_err()
        );
        assert_eq!(buffers.current, Some(10));
        assert_eq!(buffers.ready, Some(40));
        assert_eq!(buffers.pending, Some(30));
    }

    #[test]
    fn failed_session_recovery_does_not_mutate_buffer_ownership() {
        let buffers = NativePageFlipBuffers {
            current: Some(10),
            ready: Some(20),
            pending: Some(30),
        };

        let _recovery = buffers
            .prepare_session_recovery(|buffer| *buffer)
            .expect("ready buffer should be selected for recovery");

        // A KMS failure returns before completion is called.
        assert_eq!(buffers.current, Some(10));
        assert_eq!(buffers.ready, Some(20));
        assert_eq!(buffers.pending, Some(30));
    }
}

pub(crate) struct NativeEglGbmScanout {
    pub(crate) _device: gbm::Device<OwnedFd>,
    pub(crate) surface: gbm::Surface<()>,
    pub(crate) format: gbm::Format,
    pub(crate) fd: RawFd,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) egl: EglInstance,
    pub(crate) egl_display: egl::Display,
    pub(crate) egl_context: egl::Context,
    pub(crate) egl_surface: egl::Surface,
    pub(crate) scene: GlesSceneRenderer,
    pub(crate) swap_buffers_with_damage: Option<EglSwapBuffersWithDamage>,
    pub(crate) dmabuf_feedback: EglGlesDmabufFeedback,
    pub(crate) dmabuf_main_device: Option<u64>,
    pub(crate) dmabuf_main_device_path: Option<String>,
    pub(crate) dmabuf_egl_vendor: String,
    pub(crate) framebuffer_cache: NativeGbmFramebufferCache,
    pub(crate) buffers: NativePageFlipBuffers<NativePresentedGbmBuffer>,
    pub(crate) worker_queued: Option<(PageFlipToken, NativePresentedGbmBuffer)>,
    pub(crate) page_flip: AtomicCommitState,
    pub(crate) deferred_promotion_token: Option<u64>,
    pub(crate) backend_generation: u64,
    pub(crate) drm_cleanup_armed: bool,
}

// A locked GBM front buffer must stay alive while KMS may scan it out. Ready is
// not on KMS yet, pending is waiting for the DRM event, and current is the last
// completed pageflip/modeset buffer. Dropping this value releases the GBM BO
// back to the surface, so transitions are driven only by modeset/pageflip state.
pub(crate) struct NativePresentedGbmBuffer {
    pub(crate) _bo: gbm::BufferObject<()>,
    pub(crate) fb_id: u32,
}

pub(crate) struct NativeEglGbmFormatConfig {
    pub(crate) format: gbm::Format,
    pub(crate) config: egl::Config,
}

pub(crate) fn native_egl_gbm_format_candidates() -> [gbm::Format; 2] {
    [gbm::Format::Xrgb8888, gbm::Format::Argb8888]
}

pub(crate) fn choose_native_egl_gbm_format_config<T: AsFd>(
    egl: &EglInstance,
    egl_display: egl::Display,
    device: &gbm::Device<T>,
    usage: gbm::BufferObjectFlags,
) -> io::Result<NativeEglGbmFormatConfig> {
    let mut unsupported = Vec::new();
    let mut egl_errors = Vec::new();
    for format in native_egl_gbm_format_candidates() {
        let format_label = native_visual_label(format as u32);
        if !device.is_format_supported(format, usage) {
            unsupported.push(format_label);
            continue;
        }
        match choose_native_egl_config(egl, egl_display, format as u32) {
            Ok(config) => return Ok(NativeEglGbmFormatConfig { format, config }),
            Err(error) => egl_errors.push(format!("{format_label}: {error}")),
        }
    }
    let unsupported = if unsupported.is_empty() {
        "none".to_string()
    } else {
        unsupported.join(", ")
    };
    let egl_errors = if egl_errors.is_empty() {
        "none".to_string()
    } else {
        egl_errors.join("; ")
    };
    Err(io::Error::other(format!(
        "GBM/EGL has no compatible native scanout format; unsupported_by_gbm={unsupported}; egl_errors={egl_errors}"
    )))
}

#[derive(Debug, Default)]
pub(crate) struct NativeGbmFramebufferCache {
    pub(crate) entries: HashMap<NativeGbmFramebufferMetadata, u32>,
}

impl NativeGbmFramebufferCache {
    pub(crate) fn fb_id_for(
        &mut self,
        fd: BorrowedFd<'_>,
        bo: &gbm::BufferObject<()>,
    ) -> io::Result<u32> {
        let metadata = NativeGbmFramebufferMetadata::from_bo(bo);
        if let Some(fb_id) = self.entries.get(&metadata) {
            return Ok(*fb_id);
        }
        let fb_id = add_gbm_framebuffer(fd, bo)?;
        self.entries.insert(metadata, fb_id);
        Ok(fb_id)
    }

    pub(crate) fn clear(&mut self, fd: BorrowedFd<'_>) {
        for (_, fb_id) in self.entries.drain() {
            let _ = drm_ffi::mode::rm_fb(fd, fb_id);
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::DrmFramebuffer,
                None,
            );
        }
    }
}

fn finish_render_work_on_error<T, E>(
    result: Result<T, E>,
    finish_render_work: impl FnOnce(),
) -> Result<T, E> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            finish_render_work();
            Err(error)
        }
    }
}

#[cfg(test)]
mod lifecycle_render_completion_tests {
    use super::{finish_render_work_on_error, maintain_scratch_after_context_activation};
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    #[test]
    fn failed_post_draw_operation_finishes_render_work_before_error_propagates() {
        let finish_count = Cell::new(0);
        let result = finish_render_work_on_error(Err::<(), _>("swap failed"), || {
            finish_count.set(finish_count.get() + 1);
        });

        assert_eq!(result, Err("swap failed"));
        assert_eq!(finish_count.get(), 1);
    }

    #[test]
    fn successful_post_draw_operation_does_not_force_render_completion() {
        let finish_count = Cell::new(0);
        let result = finish_render_work_on_error(Ok::<_, &str>(7), || {
            finish_count.set(finish_count.get() + 1);
        });

        assert_eq!(result, Ok(7));
        assert_eq!(finish_count.get(), 0);
    }

    #[test]
    fn compatibility_scratch_deletion_waits_for_context_activation() {
        let phase = Cell::new(0);
        let now = Instant::now();
        let maintained = maintain_scratch_after_context_activation(
            Some(now),
            now,
            || {
                assert_eq!(phase.get(), 0);
                phase.set(1);
                Ok(())
            },
            |_| {
                assert_eq!(phase.get(), 1);
                phase.set(2);
            },
        )
        .expect("maintenance succeeds after the context is current");

        assert!(maintained);
        assert_eq!(phase.get(), 2);
        assert!(
            !maintain_scratch_after_context_activation(
                Some(now + Duration::from_secs(1)),
                now,
                || panic!("a future deadline must not activate the context"),
                |_| panic!("a future deadline must not destroy resources"),
            )
            .expect("future maintenance is a no-op")
        );
    }
}

fn maintain_scratch_after_context_activation(
    deadline: Option<std::time::Instant>,
    now: std::time::Instant,
    make_current: impl FnOnce() -> io::Result<()>,
    maintain: impl FnOnce(std::time::Instant),
) -> io::Result<bool> {
    if !deadline.is_some_and(|deadline| deadline <= now) {
        return Ok(false);
    }
    make_current()?;
    maintain(now);
    Ok(true)
}

impl NativeEglGbmScanout {
    pub(crate) fn finish_render_work(&self) {
        self.scene.finish_render_work();
    }

    #[cfg(feature="wallpaper-runtime")]
    pub(super) fn service_wallpaper_selection(&mut self,output:u64,background:Option<(u32,u32,u32)>)->bool{
        if self.egl.make_current(self.egl_display,Some(self.egl_surface),Some(self.egl_surface),Some(self.egl_context)).is_err(){return false;}
        if let Some((width,height,refresh))=background {
            self.scene.service_wallpaper_background(&self.egl,self.egl_display,output,(width,height),refresh);
        } else {
            self.scene.apply_wallpaper_selection(&self.egl,self.egl_display,output);
        }
        true
    }
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn service_wallpaper_pointer(
        &mut self,
        output: u64,
        sample: crate::egl_renderer::wallpaper::PointerSample,
        dispatch: crate::egl_renderer::wallpaper::PointerDispatch,
    ) -> bool {
        self.scene
            .service_wallpaper_pointer(output, sample, dispatch);
        true
    }

    pub(crate) fn set_gpu_memory_pressure(
        &mut self,
        level: crate::gpu_residency::GpuMemoryPressure,
        now: std::time::Instant,
    ) {
        self.scene.set_gpu_memory_pressure(level, now);
    }

    pub(crate) fn next_effect_scratch_maintenance_deadline(&self) -> Option<std::time::Instant> {
        self.scene.next_scratch_maintenance_deadline()
    }

    pub(crate) fn maintain_effect_scratch(&mut self, now: std::time::Instant) -> io::Result<()> {
        let deadline = self.scene.next_scratch_maintenance_deadline();
        let egl = &self.egl;
        let display = self.egl_display;
        let surface = self.egl_surface;
        let context = self.egl_context;
        let scene = &mut self.scene;
        let _ = maintain_scratch_after_context_activation(
            deadline,
            now,
            || {
                egl.make_current(display, Some(surface), Some(surface), Some(context))
                    .map_err(native_egl_io_error)
            },
            |now| {
                #[cfg(feature = "wallpaper-runtime")]
                scene.maintain_wallpaper_visibility(egl, display, now);
                scene.maintain_effect_scratch(now);
            },
        )?;
        Ok(())
    }

    pub(crate) fn effect_scratch_residency_snapshot(
        &self,
    ) -> crate::gpu_residency::EffectScratchResidencyLiveSnapshot {
        self.scene.effect_scratch_residency_snapshot()
    }

    pub(crate) fn lifecycle_animation_available(&self) -> bool {
        self.scene.lifecycle_animation_available()
    }

    pub(crate) fn squash_animation_available(&self) -> bool {
        self.scene.squash_animation_available()
    }

    pub(crate) fn reload_trusted_effect_registry(
        &mut self,
        registry: &oblivion_one::effects::TrustedEffectRegistry,
        manifest: oblivion_one::effects::EffectManifest,
    ) -> Result<
        std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>,
        oblivion_one::effects::RegistryReloadError,
    > {
        self.scene
            .reload_trusted_effect_registry(registry, manifest)
    }

    pub(crate) fn publish_material_effect_generation(
        &mut self,
        generation: &oblivion_one::effects::EffectRegistryGeneration,
    ) {
        self.scene.publish_material_effect_generation(generation);
    }

    pub(crate) fn publish_effect_registry_generation(
        &mut self,
        generation: oblivion_one::effects::EffectRegistryGeneration,
    ) -> Result<(), oblivion_one::effects::RegistryReloadError> {
        self.scene.publish_effect_registry_generation(generation)
    }

    pub(crate) fn set_cursor_image(
        &mut self,
        image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    ) {
        self.scene.set_cursor_image(image);
    }
    pub(crate) fn create(
        kms: &fs::File,
        width: u32,
        height: u32,
        backend_generation: u64,
    ) -> io::Result<Self> {
        let gbm_fd = duplicate_fd_cloexec(kms.as_raw_fd()).map_err(io::Error::from_raw_os_error)?;
        let device = gbm::Device::new(gbm_fd)?;
        let usage = gbm::BufferObjectFlags::SCANOUT | gbm::BufferObjectFlags::RENDERING;

        let egl = unsafe { EglInstance::load_required() }.map_err(native_egl_io_error)?;
        const EGL_PLATFORM_GBM_KHR: egl::Enum = 0x31d7;
        // EGL_PLATFORM_GBM_KHR requires a gbm_device pointer, not a DRM fd cast
        // to a pointer. The GBM device is kept alive by NativeEglGbmScanout.
        let egl_display = match unsafe {
            egl.get_platform_display(
                EGL_PLATFORM_GBM_KHR,
                device.as_raw_mut() as egl::NativeDisplayType,
                &[egl::ATTRIB_NONE],
            )
        } {
            Ok(display) => display,
            Err(error) => return Err(native_egl_io_error(error)),
        };
        if let Err(error) = egl.initialize(egl_display) {
            let _ = egl.terminate(egl_display);
            return Err(native_egl_io_error(error));
        }
        if let Err(error) = egl.bind_api(egl::OPENGL_ES_API) {
            let _ = egl.terminate(egl_display);
            return Err(native_egl_io_error(error));
        }
        let format_config =
            match choose_native_egl_gbm_format_config(&egl, egl_display, &device, usage) {
                Ok(format_config) => format_config,
                Err(error) => {
                    let _ = egl.terminate(egl_display);
                    return Err(error);
                }
            };
        let surface = match device.create_surface(width, height, format_config.format, usage) {
            Ok(surface) => surface,
            Err(error) => {
                let _ = egl.terminate(egl_display);
                return Err(error);
            }
        };
        let egl_config = format_config.config;
        let context_policy = EglContextPriorityPolicy::from_environment();
        let created_context: CreatedGlesContext =
            match create_compositor_gles_context(&egl, egl_display, egl_config, context_policy) {
                Ok(context) => context,
                Err(error) => {
                    let _ = egl.terminate(egl_display);
                    return Err(native_egl_io_error(error));
                }
            };
        let egl_context = created_context.context;
        let priority_report = created_context.priority;
        let egl_surface = match unsafe {
            egl.create_platform_window_surface(
                egl_display,
                egl_config,
                surface.as_raw_mut() as egl::NativeWindowType,
                &[egl::ATTRIB_NONE],
            )
        } {
            Ok(surface) => surface,
            Err(error) => {
                let _ = crate::egl_renderer::destroy_gles_context(&egl, egl_display, egl_context);
                let _ = egl.terminate(egl_display);
                return Err(native_egl_io_error(error));
            }
        };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::EglSurface,
            None,
        );
        if let Err(error) = egl.make_current(
            egl_display,
            Some(egl_surface),
            Some(egl_surface),
            Some(egl_context),
        ) {
            let _ = crate::egl_renderer::destroy_gles_surface(&egl, egl_display, egl_surface);
            let _ = crate::egl_renderer::destroy_gles_context(&egl, egl_display, egl_context);
            let _ = egl.terminate(egl_display);
            return Err(native_egl_io_error(error));
        }
        if let Err(error) = egl.swap_interval(egl_display, 1) {
            eprintln!("native EGL/GBM: EGL swap interval unavailable: {error}");
        }

        let egl_image_target_texture_2d: Option<GlEglImageTargetTexture2DOes> =
            load_egl_image_target_texture_2d(&egl).or_else(|| {
                eprintln!(
                    "native EGL/GBM: GL_OES_EGL_image entry point unavailable; dmabuf surfaces will be skipped"
                );
                None
            });
        let swap_buffers_with_damage = load_swap_buffers_with_damage(&egl, egl_display);
        let scene = match GlesSceneRenderer::new_current(
            &egl,
            width,
            height,
            egl_image_target_texture_2d,
            detect_partial_repaint_capabilities(
                &egl,
                egl_display,
                false,
                swap_buffers_with_damage.is_some(),
                swap_buffers_with_damage.is_some(),
            ),
            oblivion_one::cursor_theme::shared_compositor_cursor_image(),
        ) {
            Ok(scene) => scene,
            Err(error) => {
                let _ = egl.make_current(egl_display, None, None, None);
                let _ = crate::egl_renderer::destroy_gles_surface(&egl, egl_display, egl_surface);
                let _ = crate::egl_renderer::destroy_gles_context(&egl, egl_display, egl_context);
                let _ = egl.terminate(egl_display);
                return Err(native_egl_io_error(error));
            }
        };
        priority_report.log_startup("native-egl-gbm-opaque");
        let dmabuf_feedback = query_egl_dmabuf_feedback(&egl, egl_display);
        let (dmabuf_main_device_path, dmabuf_main_device) =
            match query_egl_main_device(&egl, egl_display) {
                Some((path, main_device)) => (Some(path), Some(main_device)),
                None => (None, None),
            };
        let vendor = egl
            .query_string(Some(egl_display), egl::VENDOR)
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "unknown".to_string());
        let version = egl
            .query_string(Some(egl_display), egl::VERSION)
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "unknown".to_string());
        let gl_info = scene.renderer_info();
        println!(
            "native EGL/GBM GLES3 renderer active: EGL {vendor} {version}; GL {} {} ({}) on {} format {}",
            gl_info.vendor,
            gl_info.renderer,
            gl_info.version,
            device.backend_name(),
            native_visual_label(format_config.format as u32)
        );

        Ok(Self {
            _device: device,
            surface,
            format: format_config.format,
            fd: kms.as_raw_fd(),
            width,
            height,
            egl,
            egl_display,
            egl_context,
            egl_surface,
            scene,
            swap_buffers_with_damage,
            dmabuf_feedback,
            dmabuf_main_device,
            dmabuf_main_device_path,
            dmabuf_egl_vendor: vendor,
            framebuffer_cache: NativeGbmFramebufferCache::default(),
            buffers: NativePageFlipBuffers::default(),
            worker_queued: None,
            page_flip: AtomicCommitState::default(),
            deferred_promotion_token: None,
            backend_generation,
            drm_cleanup_armed: true,
        })
    }

    pub(crate) fn paint_server_frame(
        &mut self,
        renderer: &mut NativeFrameRenderer,
        resolved_scene: &ResolvedNativeFrameScene<'_>,
        server: &OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        damage: &NativeOutputDamage,
    ) -> io::Result<NativePaintOutcome> {
        if !self.surface.has_free_buffers() && self.buffers.ready.is_some() {
            self.buffers.ready = None;
        }
        if !self.surface.has_free_buffers() {
            return Err(io::Error::other(
                "native EGL/GBM surface has no free buffers",
            ));
        }

        let total_start = Instant::now();
        self.egl
            .make_current(
                self.egl_display,
                Some(self.egl_surface),
                Some(self.egl_surface),
                Some(self.egl_context),
            )
            .map_err(native_egl_io_error)?;
        let request = renderer.egl_scene_draw_request(
            self.width,
            self.height,
            resolved_scene,
            server,
            input_state,
            cursor_mode,
            Some(damage.as_renderer_damage(self.width, self.height)),
        );
        let draw_start = Instant::now();
        let outcome =
            match self
                .scene
                .draw_scene(&self.egl, self.egl_display, self.egl_surface, request)
            {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.scene.finish_render_work();
                    return Err(native_egl_io_error(error));
                }
            };
        let draw_us = elapsed_micros(draw_start);
        let (scene_commit, lifecycle_evidence) = match outcome {
            EglFrameOutcome::Rendered {
                commit: scene_commit,
                lifecycle_evidence,
                ..
            } => (scene_commit, lifecycle_evidence),
            EglFrameOutcome::Skipped { stats, .. } => {
                return Ok(NativePaintOutcome::Skipped(native_egl_gbm_paint_stats(
                    self.format as u32,
                    self.width,
                    self.height,
                    draw_us,
                    0,
                    elapsed_micros(total_start),
                    stats,
                    false,
                )));
            }
            EglFrameOutcome::LifecycleFallback { stats, fallbacks } => {
                self.scene.finish_render_work();
                return Ok(NativePaintOutcome::LifecycleFallback {
                    stats: native_egl_gbm_paint_stats(
                        self.format as u32,
                        self.width,
                        self.height,
                        draw_us,
                        0,
                        elapsed_micros(total_start),
                        stats,
                        false,
                    ),
                    fallbacks,
                });
            }
        };
        let output_damage = scene_commit.repaint_plan();
        let swap_with_damage_used = self.swap_buffers_with_damage.is_some()
            && output_damage
                .swap_damage()
                .to_egl_rects(self.width, self.height)
                .is_some();
        let swap_start = Instant::now();
        let swap_result = finish_render_work_on_error(
            egl_swap_buffers_with_damage(
                &self.egl,
                self.egl_display,
                self.egl_surface,
                self.swap_buffers_with_damage,
                output_damage.swap_damage(),
                (self.width, self.height),
            ),
            || self.scene.finish_render_work(),
        );
        if let Err(error) = swap_result {
            self.scene.discard_rendered(scene_commit);
            self.scene.frame_swap_failed();
            return Err(native_egl_io_error(error));
        }
        // Compatibility EGL queries buffer age from the EGL surface and
        // settles around EGL swap order. Keep its journal in that backend's
        // swap/render domain; the explicit Atomic path supplies confirmed KMS
        // presentation transitions separately at pageflip.
        let presented_transition_damage = scene_commit.repaint_plan().render_damage.clone();
        self.scene
            .commit_presented(scene_commit, presented_transition_damage);
        let scene_stats = self.scene.last_frame_stats();
        let swap_us = elapsed_micros(swap_start);
        let bo = finish_render_work_on_error(unsafe { self.surface.lock_front_buffer() }, || {
            self.scene.finish_render_work()
        })
        .map_err(|error| io::Error::other(format!("failed to lock GBM front buffer: {error}")))?;
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        let fb_id = finish_render_work_on_error(self.framebuffer_cache.fb_id_for(fd, &bo), || {
            self.scene.finish_render_work()
        })?;
        self.buffers
            .set_ready(NativePresentedGbmBuffer { _bo: bo, fb_id });
        Ok(NativePaintOutcome::Rendered {
            stats: native_egl_gbm_paint_stats(
                self.format as u32,
                self.width,
                self.height,
                draw_us,
                swap_us,
                elapsed_micros(total_start),
                scene_stats,
                swap_with_damage_used,
            ),
            lifecycle: oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot::qualified_from_sample(
                &resolved_scene.lifecycle,
                &lifecycle_evidence,
            ),
        })
    }

    /// Capture using the compatibility backend's normal EGL context without
    /// swapping, locking a front buffer, or changing page-flip state.
    pub(crate) fn capture_scene(
        &mut self,
        resolved_scene: ResolvedNativeFrameScene<'static>,
        server: &OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        include_cursor: bool,
    ) -> io::Result<Vec<u8>> {
        let mut frozen_frame = FrozenNativeRenderFrame::freeze(
            self.width,
            self.height,
            resolved_scene,
            server,
            input_state,
            cursor_mode,
            Some(OutputDamage::Full),
        );
        self.egl
            .make_current(
                self.egl_display,
                Some(self.egl_surface),
                Some(self.egl_surface),
                Some(self.egl_context),
            )
            .map_err(native_egl_io_error)?;
        let request = frozen_frame
            .draw_request(None)
            .ok_or_else(|| io::Error::other("frozen capture frame request already consumed"))?;
        self.scene
            .capture_scene(
                &self.egl,
                self.egl_display,
                request,
                OutputFramebufferOrigin::BottomLeft,
                include_cursor,
            )
            .map_err(native_egl_io_error)
    }

    pub(crate) fn fb_id(&self) -> u32 {
        self.buffers
            .ready_or_current()
            .map(|buffer| buffer.fb_id)
            .unwrap_or(0)
    }

    pub(crate) fn prepare_session_recovery(&self) -> io::Result<NativePageFlipRecovery> {
        self.buffers.prepare_session_recovery(|buffer| buffer.fb_id)
    }

    pub(crate) fn complete_session_recovery(
        &mut self,
        recovery: NativePageFlipRecovery,
    ) -> io::Result<NativeSessionRecoveryProgress> {
        self.deferred_promotion_token = None;
        self.buffers
            .complete_session_recovery(recovery, |buffer| buffer.fb_id)
            .map(|()| NativeSessionRecoveryProgress::Complete)
    }

    pub(crate) fn finish_initial_scanout(&mut self) {
        self.buffers.finish_initial_scanout();
    }

    pub(crate) fn present(
        &mut self,
        kms: &KmsBackendSelection,
        cursor: Option<&AtomicCursorVisualState>,
        presentation_mode: oblivion_one::compositor::OutputPresentationMode,
        content_type: oblivion_one::compositor::DrmContentType,
    ) -> io::Result<Option<(u64, u32)>> {
        if self.page_flip.is_pending() || self.worker_queued.is_some() {
            return Ok(None);
        }
        let Some(buffer) = self.buffers.take_ready() else {
            return Ok(None);
        };
        let framebuffer = FramebufferId::new(buffer.fb_id)
            .ok_or_else(|| io::Error::other("ready EGL/GBM framebuffer ID is zero"))?;
        let token = PageFlipToken::new(allocate_native_page_flip_token())
            .expect("native pageflip allocator never returns zero");
        self.page_flip
            .begin(token, framebuffer, self.backend_generation, Instant::now())
            .map_err(io::Error::other)?;
        match kms.submit_flip_with_presentation(
            framebuffer,
            token,
            cursor,
            presentation_mode,
            content_type,
        ) {
            Ok(()) => {
                self.buffers.set_pending(buffer);
                Ok(Some((token.get(), framebuffer.get())))
            }
            Err(error) => {
                self.page_flip.submission_failed(token);
                self.buffers.restore_ready(buffer);
                Err(io::Error::other(error))
            }
        }
    }

    pub(crate) fn queue_worker_submission(&mut self, token: PageFlipToken) -> io::Result<u32> {
        if self.page_flip.is_pending() || self.worker_queued.is_some() {
            return Err(io::Error::other(
                "compatibility output already has an Atomic commit in flight",
            ));
        }
        let buffer = self
            .buffers
            .take_ready()
            .ok_or_else(|| io::Error::other("compatibility output has no ready buffer"))?;
        let framebuffer_id = buffer.fb_id;
        self.worker_queued = Some((token, buffer));
        Ok(framebuffer_id)
    }

    pub(crate) fn promote_worker_submission(&mut self, token: PageFlipToken) -> io::Result<()> {
        let Some((queued_token, buffer)) = self.worker_queued.take() else {
            return Err(io::Error::other(
                "compatibility worker success has no queued buffer",
            ));
        };
        if queued_token != token {
            self.worker_queued = Some((queued_token, buffer));
            return Err(io::Error::other(
                "compatibility worker success token mismatches queued buffer",
            ));
        }
        let framebuffer = FramebufferId::new(buffer.fb_id)
            .ok_or_else(|| io::Error::other("compatibility worker framebuffer ID is zero"))?;
        self.page_flip
            .begin(token, framebuffer, self.backend_generation, Instant::now())
            .map_err(io::Error::other)?;
        self.buffers.set_pending(buffer);
        Ok(())
    }

    pub(crate) fn fail_worker_submission(&mut self, token: PageFlipToken) -> io::Result<()> {
        let Some((queued_token, buffer)) = self.worker_queued.take() else {
            return Err(io::Error::other(
                "compatibility worker failure has no queued buffer",
            ));
        };
        if queued_token != token {
            self.worker_queued = Some((queued_token, buffer));
            return Err(io::Error::other(
                "compatibility worker failure token mismatches queued buffer",
            ));
        }
        self.buffers.restore_ready(buffer);
        Ok(())
    }

    pub(crate) fn suspend_abandon_worker_submission(
        &mut self,
        token: PageFlipToken,
    ) -> io::Result<()> {
        let Some((queued_token, buffer)) = self.worker_queued.take() else {
            return Ok(());
        };
        if queued_token != token {
            self.worker_queued = Some((queued_token, buffer));
            return Err(io::Error::other(
                "compatibility suspended worker token mismatches queued buffer",
            ));
        }
        self.buffers.restore_ready(buffer);
        Ok(())
    }

    pub(crate) fn drain_page_flip_events(
        &mut self,
        fd: RawFd,
        backend_kind: KmsBackendKind,
    ) -> io::Result<NativePageFlipDrain> {
        let mut drain = NativePageFlipDrain::default();
        for event in drain_drm_page_flip_events(fd)? {
            if backend_kind == KmsBackendKind::Atomic && !self.page_flip.is_pending() {
                if drain.completion.is_none() {
                    drain.completion = Some(event);
                } else {
                    drain.stale_events = drain.stale_events.saturating_add(1);
                    drain.last_stale_token = Some(event.user_data);
                }
                continue;
            }
            let expected = self.page_flip.pending_token().map(PageFlipToken::get);
            let Some(token) = PageFlipToken::new(event.user_data) else {
                drain.stale_events = drain.stale_events.saturating_add(1);
                drain.last_stale_token = Some(event.user_data);
                continue;
            };
            match self.page_flip.complete(token, self.backend_generation) {
                AtomicCompletion::Completed { .. } => {
                    if drain.completion.is_none() {
                        drain.deferred_promotion_token = Some(token.get());
                        self.deferred_promotion_token = Some(token.get());
                        drain.completion = Some(event);
                    } else {
                        drain.stale_events = drain.stale_events.saturating_add(1);
                    }
                }
                AtomicCompletion::Mismatched => {
                    drain.mismatched_events = drain.mismatched_events.saturating_add(1);
                    drain.last_mismatch = expected.map(|expected| (expected, event.user_data));
                }
                AtomicCompletion::Stale | AtomicCompletion::StaleGeneration => {
                    drain.stale_events = drain.stale_events.saturating_add(1);
                    drain.last_stale_token = Some(event.user_data);
                }
            }
        }
        Ok(drain)
    }

    pub(crate) fn page_flip_pending(&self) -> bool {
        self.page_flip.is_pending()
            || self.worker_queued.is_some()
            || self.deferred_promotion_token.is_some()
    }

    pub(crate) fn promote_page_flip(&mut self, token: PageFlipToken) -> io::Result<()> {
        if self.deferred_promotion_token != Some(token.get()) {
            return Err(io::Error::other(
                "EGL/GBM pageflip promotion token does not match deferred completion",
            ));
        }
        if !self.buffers.complete_page_flip() {
            return Err(io::Error::other(
                "EGL/GBM pageflip promotion has no pending buffer",
            ));
        }
        self.deferred_promotion_token = None;
        Ok(())
    }

    pub(crate) fn promote_worker_early_page_flip(
        &mut self,
        token: PageFlipToken,
    ) -> io::Result<()> {
        if self.deferred_promotion_token == Some(token.get()) {
            return self.promote_page_flip(token);
        }
        if self.page_flip.pending_token() != Some(token) {
            return Err(io::Error::other(
                "early worker pageflip token does not match EGL/GBM pending state",
            ));
        }
        if !matches!(
            self.page_flip.complete(token, self.backend_generation),
            AtomicCompletion::Completed { .. }
        ) {
            return Err(io::Error::other(
                "early worker pageflip did not complete EGL/GBM pending state",
            ));
        }
        if !self.buffers.complete_page_flip() {
            return Err(io::Error::other(
                "early worker pageflip has no EGL/GBM pending buffer",
            ));
        }
        Ok(())
    }

    pub(crate) fn suspend_page_flip(&mut self) {
        if let Some((_, buffer)) = self.worker_queued.take() {
            self.buffers.restore_ready(buffer);
        }
        self.page_flip.abandon();
        self.buffers.quarantine_pending_for_session_suspend();
    }

    pub(crate) fn rebind_output_epoch(&mut self, generation: u64) {
        self.backend_generation = generation;
    }

    pub(crate) fn disarm_drm_cleanup(&mut self) {
        self.drm_cleanup_armed = false;
    }

    pub(crate) fn ready_frame_queued(&self) -> bool {
        self.buffers.ready.is_some()
    }

    pub(crate) fn render_target_available(&self) -> bool {
        self.surface.has_free_buffers() || self.buffers.ready.is_some()
    }
}

impl Drop for NativeEglGbmScanout {
    fn drop(&mut self) {
        // GL textures/EGLImages are destroyed while the context is current.
        // DRM framebuffer IDs are removed before the locked GBM BO guards drop.
        let _ = self.egl.make_current(
            self.egl_display,
            Some(self.egl_surface),
            Some(self.egl_surface),
            Some(self.egl_context),
        );
        // Shutdown drains client releases immediately after scanout teardown;
        // complete any last source sampling before that ownership boundary.
        self.scene.finish_render_work();
        self.scene.destroy(&self.egl, self.egl_display);
        let _ = self.egl.make_current(self.egl_display, None, None, None);
        let _ = crate::egl_renderer::destroy_gles_surface(
            &self.egl,
            self.egl_display,
            self.egl_surface,
        );
        let _ = crate::egl_renderer::destroy_gles_context(
            &self.egl,
            self.egl_display,
            self.egl_context,
        );
        let _ = self.egl.terminate(self.egl_display);
        if self.drm_cleanup_armed {
            let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
            self.framebuffer_cache.clear(fd);
        } else {
            for _ in self.framebuffer_cache.entries.drain() {
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::DrmFramebuffer,
                    None,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn native_egl_gbm_paint_stats(
    scanout_format: u32,
    width: u32,
    height: u32,
    draw_us: u64,
    swap_us: u64,
    total_us: u64,
    scene_stats: GlesSceneFrameStats,
    swap_with_damage_used: bool,
) -> NativePaintStats {
    NativePaintStats {
        backend: NativeScanoutKind::NativeEglGbmOpaqueCompatibility,
        scanout_format: Some(scanout_format),
        width,
        height,
        bytes: 0,
        copy_bytes: 0,
        write_bytes: 0,
        gpu_draw_us: draw_us,
        egl_swap_us: swap_us,
        shm_upload_bytes: scene_stats.shm_upload_bytes,
        dmabuf_imports: scene_stats.dmabuf_imports,
        dmabuf_reuses: scene_stats.dmabuf_reuses,
        dmabuf_import_failures: scene_stats.dmabuf_import_failures,
        dmabuf_cache_entries: scene_stats.dmabuf_cache_entries,
        dmabuf_cache_peak_entries: scene_stats.dmabuf_cache_peak_entries,
        dmabuf_cache_evictions: scene_stats.dmabuf_cache_evictions,
        dmabuf_current_resource_reuses: scene_stats.dmabuf_current_resource_reuses,
        dmabuf_cache_hits: scene_stats.dmabuf_cache_hits,
        dmabuf_cache_misses: scene_stats.dmabuf_cache_misses,
        dmabuf_cache_insertions: scene_stats.dmabuf_cache_insertions,
        dmabuf_cache_evictions_dead: scene_stats.dmabuf_cache_evictions_dead,
        dmabuf_cache_evictions_surface_bound: scene_stats.dmabuf_cache_evictions_surface_bound,
        dmabuf_cache_evictions_surface_destroyed: scene_stats
            .dmabuf_cache_evictions_surface_destroyed,
        dmabuf_cache_max_entries_for_one_surface: scene_stats
            .dmabuf_cache_max_entries_for_one_surface,
        surface_resource_candidates: scene_stats.surface_resource_candidates,
        surface_resource_consumers: scene_stats.surface_resource_consumers,
        surface_resource_deferred: scene_stats.surface_resource_deferred,
        shm_full_resyncs: scene_stats.shm_full_resyncs,
        scene_rebuild: if scene_stats.scene_rebuilt {
            DesktopSceneRebuildKind::Full
        } else {
            DesktopSceneRebuildKind::None
        },
        frame_copy: DesktopFrameCopyKind::None,
        total_us,
        render_us: draw_us,
        copy_us: 0,
        write_us: 0,
        gles_repaint: Some(scene_stats),
        swap_with_damage_used,
    }
}

pub(crate) fn native_egl_io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}
