use super::*;
use oblivion_one::compositor::{
    RenderableSurfaceDamage, ResolvedEffectScene, SurfaceCommitSequence, SurfaceDamageRect,
    SurfaceOpaqueRegion, SurfacePlacement, SurfaceRenderBackend,
};
use oblivion_one::core::SceneNodeId;
use oblivion_one::effects::{
    CompiledFrameGraph, CompiledRenderPass, CustomFragmentSpec, DualKawaseBlurSpec,
    EffectAlphaMode, EffectColorConversion, EffectFailurePolicy, EffectFootprint,
    EffectFrameDemand, EffectInstanceExecutionDemand, EffectNode, EffectNodeId,
    EffectParameterBlock, EffectPassExecutionDemand, EffectProgram, EffectProgramId, EffectRect,
    EffectRegion, EffectSource, EffectWorkingSpace, GraphTextureId, GraphTexturePhysicalRect,
    GraphTexturePlan, GraphTextureSource, RenderPassKind, ShaderModuleId, validate_effect_program,
};
use oblivion_one::presentation_animation::{
    AnimationTime, PresentationEngine, PresentationGroupOpacity, PresentationOpacity,
    PresentationRect, PresentationRetainedVisualIdentity, PresentationRetainedVisualKind,
};
use oblivion_one::render_backend::buffer::{
    BufferIdAllocator, BufferSize, CommittedSurfaceBuffer, DmabufBufferHandle, DmabufImageKey,
    DmabufPlane, DmabufPlaneDescriptor, DrmFormat, DrmModifier,
};
use oblivion_one::window_lifecycle_animation::{
    LifecycleDirection, LifecycleEffectKind, LifecycleSceneSample, LifecycleVisualGroup,
    LifecycleVisualSource, LifecycleVisualSourceKind, LifecycleWindowSample,
};

pub(super) fn test_lifecycle_identity(
    window_id: oblivion_one::compositor::WindowId,
    started_at: u64,
) -> PresentationRetainedVisualIdentity {
    PresentationEngine::enabled()
        .begin_retained_visual(
            SceneNodeId::from_raw(window_id.get()).expect("test scene node"),
            PresentationRetainedVisualKind::WindowLifecycle,
            AnimationTime::from_nanos(started_at),
        )
        .expect("test retained identity")
}

pub(super) fn test_lifecycle_identity_sequence(
    window_id: oblivion_one::compositor::WindowId,
    count: usize,
) -> Vec<PresentationRetainedVisualIdentity> {
    test_lifecycle_identities_for_windows(&vec![window_id; count])
}

pub(super) fn test_lifecycle_identities_for_windows(
    window_ids: &[oblivion_one::compositor::WindowId],
) -> Vec<PresentationRetainedVisualIdentity> {
    let mut engine = PresentationEngine::enabled();
    window_ids
        .iter()
        .enumerate()
        .map(|(index, window_id)| {
            let scene_node_id = SceneNodeId::from_raw(window_id.get()).expect("test scene node");
            engine
                .begin_retained_visual(
                    scene_node_id,
                    PresentationRetainedVisualKind::WindowLifecycle,
                    AnimationTime::from_nanos(index as u64 + 1),
                )
                .expect("test retained identity sequence")
        })
        .collect()
}

const XR24: u32 = u32::from_le_bytes(*b"XR24");
const AR24: u32 = u32::from_le_bytes(*b"AR24");

fn egl_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    // The lock protects serialization only; a failed test cannot corrupt shared lock state.
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) struct GlesEffectTestHarness {
    pub(in crate::egl_renderer) egl: EglInstance,
    pub(in crate::egl_renderer) display: egl::Display,
    context: egl::Context,
    surface: egl::Surface,
    pub(super) gl: glow::Context,
    pub(super) renderer: GlesSceneRenderer,
    test_output_texture: Option<glow::Texture>,
    test_output_framebuffer: Option<glow::Framebuffer>,
    _egl_test_lock: std::sync::MutexGuard<'static, ()>,
}

pub(super) fn draw_lifecycle_markers_for_test(
    harness: &mut GlesEffectTestHarness,
    identities: &[PresentationRetainedVisualIdentity],
) -> RendererResult<()> {
    let renderer = &mut harness.renderer;
    let (_, mut dispatcher) = renderer.lifecycle.replay_dispatch_parts();
    let target_space = crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::output(
        renderer.scene_state.current_size,
        renderer.scene_state.current_framebuffer_origin,
    );
    let mut context = LifecycleRenderContext::new(
        &harness.gl,
        &mut renderer.scene_state,
        &mut renderer.effect_runtime,
        renderer.resources.texture_view(),
        target_space,
    );
    for identity in identities {
        dispatcher.draw_marker(&mut context, *identity, None)?;
    }
    Ok(())
}

impl GlesEffectTestHarness {
    pub(super) fn new(width: u32, height: u32) -> Self {
        Self::new_with_capabilities(
            width,
            height,
            EglPartialRepaintCapabilities {
                buffer_age: false,
                partial_render_repair: false,
                swap_buffers_with_damage: false,
            },
        )
    }

    pub(super) fn new_with_partial_repaint(width: u32, height: u32) -> Self {
        Self::new_with_capabilities(
            width,
            height,
            EglPartialRepaintCapabilities {
                buffer_age: true,
                partial_render_repair: true,
                swap_buffers_with_damage: true,
            },
        )
    }

    fn new_with_capabilities(
        width: u32,
        height: u32,
        repaint_capabilities: EglPartialRepaintCapabilities,
    ) -> Self {
        let egl_test_lock = egl_test_lock();
        const EGL_PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31dd;
        let egl = unsafe { EglInstance::load_required() }
            .expect("EGL loader is required for the effect coordinate test");
        let display = unsafe {
            egl.get_platform_display(
                EGL_PLATFORM_SURFACELESS_MESA,
                std::ptr::null_mut(),
                &[egl::ATTRIB_NONE],
            )
            .or_else(|_| {
                egl.get_display(egl::DEFAULT_DISPLAY)
                    .ok_or(egl::Error::BadDisplay)
            })
        }
        .expect("EGL display is available");
        egl.initialize(display).expect("EGL initializes");
        egl.bind_api(egl::OPENGL_ES_API)
            .expect("EGL binds the GLES API");
        let config_attributes = [
            egl::SURFACE_TYPE,
            egl::PBUFFER_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES3_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::ALPHA_SIZE,
            8,
            egl::NONE,
        ];
        let count = egl
            .matching_config_count(display, &config_attributes)
            .expect("EGL returns GLES3 pbuffer configs");
        assert!(count > 0, "EGL exposes a GLES3 pbuffer config");
        let mut configs = Vec::with_capacity(count);
        egl.choose_config(display, &config_attributes, &mut configs)
            .expect("EGL chooses a GLES3 pbuffer config");
        let config = configs[0];
        let context = create_gles_context(&egl, display, config).expect("GLES3 context creates");
        let surface = egl
            .create_pbuffer_surface(
                display,
                config,
                &[
                    egl::WIDTH,
                    width as egl::Int,
                    egl::HEIGHT,
                    height as egl::Int,
                    egl::NONE,
                ],
            )
            .expect("GLES3 pbuffer surface creates");
        egl.make_current(display, Some(surface), Some(surface), Some(context))
            .expect("EGL makes the GLES3 context current");
        let cursor_image = Arc::new(
            CompositorCursorImage::from_argb8888(vec![0xffff_ffff], 1, 1, 0, 0)
                .expect("test cursor image is valid"),
        );
        let renderer = GlesSceneRenderer::new_current(
            &egl,
            width,
            height,
            None,
            repaint_capabilities,
            cursor_image,
        )
        .expect("test GLES renderer creates");
        // Same loader wrapping as production, so the dedup cache stays in
        // step with program changes made through the test's own handle.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                let real = egl
                    .get_proc_address(name)
                    .map(|symbol| symbol as *const c_void)
                    .unwrap_or(ptr::null());
                crate::egl_renderer::gl_dedup::wrap(name, real)
            })
        };
        Self {
            _egl_test_lock: egl_test_lock,
            egl,
            display,
            context,
            surface,
            gl,
            renderer,
            test_output_texture: None,
            test_output_framebuffer: None,
        }
    }

    pub(super) fn install_texture_backed_output(&mut self) {
        assert!(self.test_output_texture.is_none());
        let width = self.renderer.scene_state.current_size.0;
        let height = self.renderer.scene_state.current_size.1;
        let texture = unsafe { self.gl.create_texture().expect("output texture creates") };
        let framebuffer = unsafe {
            self.gl
                .create_framebuffer()
                .expect("output framebuffer creates")
        };
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::NEAREST as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            assert_eq!(
                self.gl.check_framebuffer_status(glow::FRAMEBUFFER),
                glow::FRAMEBUFFER_COMPLETE,
                "test output framebuffer is complete"
            );
        }
        self.renderer.scene_state.active_output_framebuffer = Some(framebuffer);
        self.renderer.scene_state.active_output_texture = Some(texture);
        self.test_output_texture = Some(texture);
        self.test_output_framebuffer = Some(framebuffer);
        self.renderer.establish_ordinary_scene_state();
    }
}

impl Drop for GlesEffectTestHarness {
    fn drop(&mut self) {
        self.renderer.destroy(&self.egl, self.display);
        unsafe {
            if let Some(framebuffer) = self.test_output_framebuffer.take() {
                self.gl.delete_framebuffer(framebuffer);
            }
            if let Some(texture) = self.test_output_texture.take() {
                self.gl.delete_texture(texture);
            }
        }
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_surface(self.display, self.surface);
        let _ = self.egl.destroy_context(self.display, self.context);
        let _ = self.egl.terminate(self.display);
    }
}

mod gl_call_cost;
mod support;
use support::*;

pub(super) fn lifecycle_test_lamp_sample(progress: f64) -> LifecycleSceneSample {
    support::lamp_test_sample(progress)
}

pub(super) fn lifecycle_test_surface_fixture(
    surface_id: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    color: u32,
    buffer_ids: &mut BufferIdAllocator,
) -> RenderableSurface {
    support::lifecycle_test_surface(surface_id, x, y, width, height, color, buffer_ids)
}

pub(super) fn lifecycle_shm_surface(damage: RenderableSurfaceDamage) -> RenderableSurface {
    support::test_shm_surface(damage)
}

pub(super) fn lifecycle_transfer_color(x: u32, logical_y: u32) -> [u8; 4] {
    support::lifecycle_transfer_test_color(x, logical_y)
}

pub(super) fn lifecycle_transfer_fill_pattern(
    harness: &GlesEffectTestHarness,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    support::fill_lifecycle_transfer_test_pattern(harness, framebuffer_origin);
}

pub(super) fn lifecycle_transfer_texture_key(width: u32, height: u32) -> EffectTextureKey {
    support::lifecycle_transfer_test_texture_key(width, height)
}

pub(super) fn lifecycle_transfer_read_pixels(
    harness: &mut GlesEffectTestHarness,
    target: &PooledEffectTexture,
    width: u32,
    height: u32,
) -> Vec<u8> {
    support::read_effect_texture_pixels(harness, target, width, height)
}

pub(super) fn lifecycle_transfer_assert_pixel(
    pixels: &[u8],
    width: u32,
    x: u32,
    y: u32,
    expected: [u8; 4],
) {
    support::assert_effect_test_pixel(pixels, width, x, y, expected);
}

mod checkpoint_causal_gles;
mod checkpoint_pruning_gles;
mod checkpoint_replay;
mod dependency_free_replay_cache;
mod effect_capture;
mod effect_passes;
mod effect_replay;
mod egl_config;
mod egl_resources;
mod lifecycle_integration;
mod retained_outputs;
mod rgba16f_store;
pub(crate) mod color_transform;
mod resize_morph;
mod resize_edge_fill;
mod scene_rendering;
mod screencopy_blit;

mod effect_session;
mod presentation_clip;
mod primary_coverage;
