use std::{
    collections::{HashMap, HashSet},
    error::Error,
    ffi::c_void,
    io, ptr,
    sync::Arc,
};

use glow::HasContext;
use khronos_egl as egl;
#[cfg(test)]
use oblivion_one::compositor::{DecorationRenderPrimitive, DecorationSceneSnapshot};
use oblivion_one::effects::{
    EffectGenerationPublisher, EffectManifest, EffectRect, EffectRegion, EffectRegistry,
    EffectRegistryGeneration, EffectWorkingSpace, FrameExecutionPlan, RegistryReloadError,
    TrustedEffectRegistry, compile_frame_execution_plan, plan_effect_execution_demand,
    reload_with_publisher,
};
#[cfg(test)]
use oblivion_one::window_lifecycle_animation::LifecycleVisualGroup;
use oblivion_one::{
    compositor::{
        self, DecorationRenderInstance, DesktopVisualState, RenderableSurface, VisualGroupId,
    },
    cursor_theme::CompositorCursorImage,
    window_lifecycle_animation::{
        LifecycleEffectKind, LifecycleFrameSample, LifecycleFrameSnapshot, LifecyclePainterOrder,
        LifecycleRenderEvidence, LifecycleRenderEvidenceEntry, LifecycleRenderFallbackEntry,
        LifecycleRenderFallbackReason, LifecycleRenderFallbacks, LifecycleSceneSample,
        LifecycleVisualSource, LifecycleVisualSourceKind, lamp_motion_channels,
        lifecycle_visual_transition_bounds, visible_lifecycle_samples,
    },
};

mod checkpoint;
mod damage;
pub(crate) mod dmabuf;
mod effects;
mod egl_support;
mod frame;
mod geometry;
pub(crate) mod primary_coverage;
pub(crate) mod gl_call_count;
pub(crate) mod gl_dedup;
mod lifecycle;
pub(crate) mod native_fence;
mod program;
mod color_transform;
mod repaint_feedback;
mod resize_morph;
mod resources;
mod scene;
mod scene_state;
#[cfg(feature = "wallpaper-runtime")]
pub(crate) mod static_wallpaper;
pub(crate) mod screencopy_blit;
pub(crate) mod cursor_gpu;
mod vertex_stream;
// Not admitted to client feedback until the raw plane importer is qualified.
#[cfg(feature = "wallpaper-runtime")]
pub(crate) mod wallpaper;
#[cfg(feature = "wallpaper-runtime")]
pub(crate) mod wallpaper_color;
#[allow(dead_code)]
mod yuv;

pub(in crate::egl_renderer) use checkpoint::{
    CheckpointCausalState, EglCheckpointSceneCausalSnapshot,
};
#[cfg(test)]
pub(crate) use effects::replay_capture_region_layout;
pub(crate) use effects::{
    effect_pass_counters_json, retained_effect_output_counters, set_checkpoint_cache_enabled,
    set_effect_coverage_enabled, set_exec_trace_requested, set_retained_effect_outputs_enabled,
    set_scene_trace_frames, set_scene_trace_probe, set_scene_trace_probe_size,
    set_shared_backdrops_enabled, set_terminal_fusion_allowed,
};
pub(crate) use egl_support::{
    CreatedGlesContext, EglContextPriorityPolicy, EglSwapBuffersWithDamage,
    choose_native_egl_config, choose_surfaceless_egl_config, create_compositor_gles_context,
    destroy_gles_context, destroy_gles_surface, detect_partial_repaint_capabilities,
    egl_swap_buffers_with_damage, load_egl_image_target_texture_2d, load_swap_buffers_with_damage,
    native_visual_label,
};
#[cfg(test)]
pub(in crate::egl_renderer) use egl_support::{
    EGL_CONTEXT_PRIORITY_HIGH_IMG, EGL_CONTEXT_PRIORITY_LEVEL_IMG, EGL_CONTEXT_PRIORITY_LOW_IMG,
    EGL_CONTEXT_PRIORITY_MEDIUM_IMG, EGL_CONTEXT_PRIORITY_REALTIME_NV, EglContextCreationCandidate,
    EglContextPriorityLevel, EglPriorityExtensionSupport, NativeEglConfigCandidate,
    create_context_from_candidates, create_gles_context, egl_priority_extension_support,
    format_gles3_context_error, gles_context_attributes, has_egl_img_context_priority,
    native_egl_config_candidate_matches, native_egl_config_candidate_matches_common,
    plan_gles_context_candidates, retain_context_when_priority_query_fails,
    select_native_egl_config_candidate, select_native_egl_visual_format,
};
pub(in crate::egl_renderer) use egl_support::{native_egl_debug_enabled, query_egl_buffer_age};
#[cfg(test)]
pub(in crate::egl_renderer) use frame::{
    LegacySceneScissoredPhase, legacy_scene_scissored_phase_plan,
};
pub(in crate::egl_renderer) use frame::{
    resolve_scene_damage_authority, split_external_overlay_surfaces,
};
pub(in crate::egl_renderer) use geometry::{
    ensure_vertex_buffer_capacity, gl_scissor_to_output_rect, intersect_output_rect,
    output_rect_for_egl_clip,
};
pub(in crate::egl_renderer) use scene::{
    EglSceneCacheKey, EglSceneSurfaceSignature, push_egl_decoration_instance,
    push_egl_surface_commands, push_output_background_command,
};
#[cfg(test)]
pub(in crate::egl_renderer) use scene::{egl_scene_surface_signatures, rgba_to_pixel};

pub(crate) use frame::{
    CaptureCursorOverlay, EglFrameOutcome, EglOutputRenderTarget, EglSceneDrawRequest,
    EglSceneFrameCommit, FrameSkipReason, GlesSceneFrameStats,
};
pub(crate) use resources::EglImageGuard;

pub(crate) use damage::{
    BufferAge, EglPartialRepaintCapabilities, FullRepaintReason, OutputDamage, OutputRect,
    PartialRepaintPlanner, RepaintMode, render_target_buffer_age,
};
use damage::{EglOutputDamage, EglOutputDamageTracker, RenderExecution, RepaintPlan};
#[cfg(test)]
pub(crate) use damage::{PartialRepaintComplexityAction, PartialRepaintComplexityPolicy};
#[cfg(test)]
use effects::ShaderProgramCache;
use effects::{
    DamageTraceSnapshot, EffectExecutionContext, EffectExecutionTrace, EffectFailureReason,
    EffectGlResourceCache, EffectRepaintProvenanceSnapshot, EffectRuntime,
    EffectRuntimeCaptureSnapshot, FrameTraceSummary, RepaintPlanTraceSnapshot,
};
use effects::{EffectTextureFilter, EffectTextureFormat, EffectTextureKey, PooledEffectTexture};
#[cfg(test)]
use geometry::push_draw_command;
use geometry::{
    EglDrawCommand, EglDrawLayer, EglLampDrawCommand, EglLampVertex, EglRect, EglTexturedVertex,
    EglUvRect, EglVisibilityDecision, MIN_VERTEX_BUFFER_BYTES, SurfaceConsumerPlan,
    SurfaceSampling, VERTEX_STRIDE, push_draw_command_with_uv, surface_sampling_for_plan,
};
use lifecycle::{
    LifecycleCaptureSnapshot, LifecycleRenderContext, LifecycleRenderState,
    LifecycleResolvedVisualResource,
};
use program::create_texture_program;
use resources::{RendererResourceCaptureSnapshot, RendererResourceState, ResourceTextureView};
use scene_state::{SceneCaptureSnapshot, SceneRenderState, SceneTextureSources};

pub(crate) type RendererResult<T> = Result<T, Box<dyn Error>>;
pub(crate) type EglInstance = egl::DynamicInstance<egl::EGL1_5>;
type GlTexture = <glow::Context as HasContext>::Texture;
type GlProgram = <glow::Context as HasContext>::Program;
type GlBuffer = <glow::Context as HasContext>::Buffer;
type GlVertexArray = <glow::Context as HasContext>::VertexArray;
pub(crate) type GlEglImageTargetTexture2DOes = unsafe extern "system" fn(u32, *mut c_void);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputFramebufferOrigin {
    BottomLeft,
    TopLeftScanout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EffectFramebufferTarget {
    pub(crate) framebuffer: Option<glow::Framebuffer>,
}

impl EffectFramebufferTarget {
    pub(crate) const fn new(framebuffer: Option<glow::Framebuffer>) -> Self {
        Self { framebuffer }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EffectExecutionTargets {
    pub(crate) baseline_read: EffectFramebufferTarget,
    pub(crate) composition_draw: EffectFramebufferTarget,
}

impl EffectExecutionTargets {
    pub(crate) const fn ordinary(output: EffectFramebufferTarget) -> Self {
        Self {
            baseline_read: output,
            composition_draw: output,
        }
    }

    pub(crate) fn uses_separate_targets(self) -> bool {
        self.baseline_read.framebuffer != self.composition_draw.framebuffer
    }
}

pub(crate) struct GlesSceneRenderer {
    incomplete_primary_targets: smallvec::SmallVec<[(glow::Framebuffer, OutputDamage); 4]>,
    incomplete_target_tracking_overflow: bool,
    cursor_image: std::sync::Arc<CompositorCursorImage>,
    gl: glow::Context,
    effect_runtime: EffectRuntime,
    scene_state: SceneRenderState,
    lifecycle: LifecycleRenderState,
    resources: RendererResourceState,
    #[cfg(feature = "wallpaper-runtime")]
    wallpaper: wallpaper::NativeWallpaper,
    #[cfg(feature = "wallpaper-runtime")]
    wallpaper_revision: wallpaper::WallpaperRevision,
}

struct CaptureRendererState {
    scene: SceneCaptureSnapshot,
    effect_runtime: EffectRuntimeCaptureSnapshot,
    lifecycle: LifecycleCaptureSnapshot,
    resources: RendererResourceCaptureSnapshot,
}

impl CaptureRendererState {
    fn take(renderer: &GlesSceneRenderer) -> Self {
        Self {
            scene: SceneCaptureSnapshot::take(&renderer.scene_state),
            effect_runtime: EffectRuntimeCaptureSnapshot::take(&renderer.effect_runtime),
            lifecycle: renderer.lifecycle.capture_snapshot(),
            resources: renderer.resources.capture_snapshot(),
        }
    }

    fn restore(self, renderer: &mut GlesSceneRenderer) {
        self.scene.restore(&mut renderer.scene_state);
        self.effect_runtime.restore(&mut renderer.effect_runtime);
        renderer.lifecycle.restore_capture_snapshot(self.lifecycle);
        renderer.resources.restore_capture_snapshot(self.resources);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GlesRendererInfo {
    pub vendor: String,
    pub renderer: String,
    pub version: String,
}

impl GlesSceneRenderer {
    pub(crate) fn set_scratch_residency_publisher(
        &mut self,
        publisher: Option<
            std::sync::Arc<crate::gpu_residency::AtomicEffectScratchResidencySnapshot>,
        >,
    ) {
        self.effect_runtime
            .effect_resources
            .set_scratch_residency_publisher(publisher);
    }

    pub(crate) fn set_gpu_memory_pressure(
        &mut self,
        level: crate::gpu_residency::GpuMemoryPressure,
        now: std::time::Instant,
    ) {
        self.effect_runtime
            .effect_resources
            .set_memory_pressure(level, now);
    }

    pub(crate) fn next_scratch_maintenance_deadline(&self) -> Option<std::time::Instant> {
        let deadline = self
            .effect_runtime
            .effect_resources
            .next_scratch_maintenance_deadline()
            .into_iter()
            .chain(self.resources.next_upload_maintenance_deadline())
            .chain(self.scene_state.cpu_geometry_trim_deadline);
        #[cfg(feature = "wallpaper-runtime")]
        let deadline = deadline.chain(self.wallpaper.visibility_deadline());
        deadline.min()
    }

    pub(crate) fn effect_scratch_residency_snapshot(
        &self,
    ) -> crate::gpu_residency::EffectScratchResidencyLiveSnapshot {
        self.effect_runtime
            .effect_resources
            .effect_scratch_residency_snapshot()
    }

    pub(crate) fn maintain_effect_scratch(&mut self, now: std::time::Instant) -> bool {
        self.resources.maintain_upload_storage(now);
        self.scene_state.maintain_cpu_geometry_capacity(now);
        self.effect_runtime
            .effect_resources
            .maintain_scratch(&self.gl, now)
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(crate) fn maintain_wallpaper_visibility(
        &mut self,
        egl: &EglInstance,
        display: egl::Display,
        now: std::time::Instant,
    ) {
        let previous_layer = self
            .resources
            .wallpaper_pixel_source()
            .map(|(layer, _)| layer);
        if self
            .wallpaper
            .maintain_visibility(egl, display, &self.gl, now)
        {
            self.resources
                .set_wallpaper_texture(self.wallpaper.texture());
            self.note_wallpaper_content_changed(
                previous_layer
                    != self
                        .resources
                        .wallpaper_pixel_source()
                        .map(|(layer, _)| layer),
            );
        }
    }

    #[cfg(feature="wallpaper-runtime")]
    pub(crate) fn apply_wallpaper_selection(&mut self,egl:&EglInstance,display:egl::Display,output:u64){
        let previous=self.resources.wallpaper_pixel_source().map(|(layer,_)|layer);
        if self.wallpaper.apply_selection(egl,display,&self.gl,output){
            self.resources.set_wallpaper_texture(self.wallpaper.texture());
            self.note_wallpaper_content_changed(previous!=self.resources.wallpaper_pixel_source().map(|(layer,_)|layer));
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(crate) fn service_wallpaper_background(
        &mut self, egl: &EglInstance, display: egl::Display,
        output: u64, size: (u32,u32), refresh: u32,
    ) {
        // Ignore a queued background operation if playback was disabled,
        // the lock screen appeared, or the fullscreen policy changed.
        if wallpaper::published_visibility(output) != Some(true)
            || !wallpaper::managed::continue_fullscreen(output)
            || size.0 == 0 || size.1 == 0 {
            return;
        }
        self.wallpaper.set_output(output, true, refresh);
        self.wallpaper.set_background(true);
        let previous = self.resources.wallpaper_pixel_source().map(|(layer,_)|layer);
        let changed = self.wallpaper.pump(egl,display,&self.gl,size);
        let texture_changed = self.resources.set_wallpaper_texture(self.wallpaper.texture());
        if changed || texture_changed {
            self.note_wallpaper_content_changed(previous != self.resources.wallpaper_pixel_source().map(|(layer,_)|layer));
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(crate) fn service_wallpaper_pointer(
        &mut self,
        output: u64,
        sample: wallpaper::PointerSample,
        dispatch: wallpaper::PointerDispatch,
    ) {
        self.wallpaper.service_pointer(output, sample, dispatch);
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn note_wallpaper_content_changed(&mut self, source_changed: bool) {
        if source_changed {
            self.wallpaper_revision.source_changed();
        } else {
            self.wallpaper_revision.changed();
        }
        // Native pixels enter the ordinary checkpoint command identity.
        // Existing causal prefix/region proofs invalidate dependent effects,
        // without dropping unrelated textures or the reusable causal arena.
        self.resources
            .set_wallpaper_pixel_revision(self.wallpaper_revision.current());
    }

    pub(crate) fn finish_render_work(&self) {
        unsafe { self.gl.finish() };
    }

    pub(crate) const fn lifecycle_animation_available(&self) -> bool {
        self.lifecycle.lamp_available()
    }

    /// Squash reuses the mandatory textured scene program. Renderer creation
    /// fails if that program cannot be compiled and linked.
    pub(crate) const fn squash_animation_available(&self) -> bool {
        true
    }

    pub(crate) fn invalidate_presented_damage_history(&mut self) {
        self.scene_state.repaint_planner.invalidate();
        self.scene_state.repaint_gpu_timer.invalidate();
        self.scene_state.presented_scene_key = None;
        self.effect_runtime
            .effect_resources
            .invalidate_checkpoint_capture_contents();
    }

    pub(crate) fn new_current(
        egl: &EglInstance,
        width: u32,
        height: u32,
        egl_image_target_texture_2d: Option<GlEglImageTargetTexture2DOes>,
        partial_repaint_capabilities: EglPartialRepaintCapabilities,
        cursor_image: std::sync::Arc<CompositorCursorImage>,
    ) -> RendererResult<Self> {
        gl_dedup::set_get_current_context(
            egl.get_proc_address("eglGetCurrentContext")
                .map(|symbol| symbol as *const c_void),
        );
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                let real = egl
                    .get_proc_address(name)
                    .map(|symbol| symbol as *const c_void)
                    .unwrap_or(ptr::null());
                gl_dedup::wrap(name, gl_call_count::wrap(name, real))
            })
        };
        let program = create_texture_program(&gl)?;
        let effect_programs = EffectRuntime::create_programs(&gl)?;
        let lamp_program = program::create_lamp_program(&gl).ok();
        let scene_vertex_array = unsafe { gl.create_vertex_array().map_err(io::Error::other)? };
        let scene_vertex_buffer = unsafe { gl.create_buffer().map_err(io::Error::other)? };
        let overlay_vertex_array = unsafe { gl.create_vertex_array().map_err(io::Error::other)? };
        let overlay_vertex_buffer = unsafe { gl.create_buffer().map_err(io::Error::other)? };
        let squash_vertex_array = unsafe { gl.create_vertex_array().map_err(io::Error::other)? };
        let squash_vertex_buffer = unsafe { gl.create_buffer().map_err(io::Error::other)? };
        let lamp_vertex_array = unsafe { gl.create_vertex_array().map_err(io::Error::other)? };
        let lamp_vertex_buffer = unsafe { gl.create_buffer().map_err(io::Error::other)? };
        unsafe {
            for (vertex_array, vertex_buffer) in [
                (scene_vertex_array, scene_vertex_buffer),
                (overlay_vertex_array, overlay_vertex_buffer),
                (squash_vertex_array, squash_vertex_buffer),
            ] {
                gl.bind_vertex_array(Some(vertex_array));
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertex_buffer));
                gl.buffer_data_size(
                    glow::ARRAY_BUFFER,
                    MIN_VERTEX_BUFFER_BYTES as i32,
                    glow::DYNAMIC_DRAW,
                );
                gl.enable_vertex_attrib_array(0);
                gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, VERTEX_STRIDE, 0);
                gl.enable_vertex_attrib_array(1);
                gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, VERTEX_STRIDE, 8);
            }
            gl.bind_vertex_array(Some(lamp_vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(lamp_vertex_buffer));
            gl.buffer_data_size(
                glow::ARRAY_BUFFER,
                MIN_VERTEX_BUFFER_BYTES as i32,
                glow::STATIC_DRAW,
            );
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, VERTEX_STRIDE, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, VERTEX_STRIDE, 8);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_vertex_array(None);
            gl.use_program(Some(program));
            if let Some(location) = gl.get_uniform_location(program, "u_texture") {
                gl.uniform_1_i32(Some(&location), 0);
            }
            if let Some(location) = gl.get_uniform_location(program, "u_opacity") {
                gl.uniform_1_f32(Some(&location), 1.0);
            }
            effect_programs.initialize_uniforms(&gl);
            if let Some(lamp_program) = lamp_program {
                gl.use_program(Some(lamp_program));
                if let Some(location) = gl.get_uniform_location(lamp_program, "u_texture") {
                    gl.uniform_1_i32(Some(&location), 0);
                }
            }
            gl.use_program(Some(program));
            gl.enable(glow::BLEND);
            gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.viewport(0, 0, width as i32, height as i32);
        }

        let lifecycle = LifecycleRenderState::new(
            &gl,
            lamp_program,
            lamp_vertex_array,
            lamp_vertex_buffer,
            squash_vertex_array,
            squash_vertex_buffer,
            MIN_VERTEX_BUFFER_BYTES,
        );
        let effect_runtime = EffectRuntime::new(&gl, egl, effect_programs)?;
        for _ in 0..4 {
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::VertexArrayObject,
                None,
            );
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::GlBufferObject,
                None,
            );
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::UploadBufferBacking,
                Some(MIN_VERTEX_BUFFER_BYTES as u64),
            );
        }
        let presentation_opacity_location =
            unsafe { gl.get_uniform_location(program, "u_opacity") };
        let corner_rect_location = unsafe { gl.get_uniform_location(program, "u_corner_rect") };
        let corner_radius_location = unsafe { gl.get_uniform_location(program, "u_corner_radius") };
        let shadow_box_location = unsafe { gl.get_uniform_location(program, "u_shadow_box") };
        let shadow_window_location = unsafe { gl.get_uniform_location(program, "u_shadow_window") };
        let shadow_params_location = unsafe { gl.get_uniform_location(program, "u_shadow_params") };
        let repaint_planner =
            PartialRepaintPlanner::new_configured((width, height), partial_repaint_capabilities);
        let repaint_gpu_timer = effects::RepaintGpuTimer::new(
            &gl,
            repaint_planner.adaptive_feedback_enabled(),
            |name| {
                egl.get_proc_address(name)
                    .map(|symbol| symbol as *const c_void)
            },
        );
        let scene_samplers = scene_state::create_scene_samplers(&gl);
        let plain_program = scene_state::create_plain_scene_program(&gl);
        let instanced_region_program = scene_state::create_instanced_region_program(&gl);
        Ok(Self {
            incomplete_primary_targets: Default::default(),
            incomplete_target_tracking_overflow: false,
            gl,
            effect_runtime,
            scene_state: SceneRenderState {
                program,
                scene_samplers,
                plain_program,
                instanced_region_program,
                #[cfg(feature = "wallpaper-runtime")]
                wallpaper_color: None,
                #[cfg(feature = "wallpaper-runtime")]
                wallpaper_color_programs: Default::default(),
                presentation_opacity_location,
                corner_rect_location,
                corner_radius_location,
                shadow_box_location,
                shadow_window_location,
                shadow_params_location,
                window_corner_masks: Vec::new(),
                window_shadow_style: None,
                scene_vertex_array,
                scene_vertex_buffer,
                scene_vertex_buffer_capacity: MIN_VERTEX_BUFFER_BYTES,
                scene_vertex_stream: vertex_stream::VertexStream::new(128 * 1024),
                scene_geometry_dirty: true,
                #[cfg(feature = "wallpaper-runtime")]
                login_wallpaper_zoomed: false,
                cpu_geometry_trim_deadline: None,
                overlay_vertex_array,
                overlay_vertex_buffer,
                overlay_vertex_buffer_capacity: MIN_VERTEX_BUFFER_BYTES,
                overlay_vertex_stream: vertex_stream::VertexStream::new(4096),
                overlay_geometry_dirty: true,
                current_framebuffer_origin: OutputFramebufferOrigin::BottomLeft,
                current_size: (width, height),
                vertices: Vec::new(),
                commands: Vec::new(),
                surface_quad_cache: scene::SurfaceQuadCache::default(),
                capture_layers: Vec::new(),
                capture_visual_groups: Vec::new(),
                capture_unclipped_visual_groups: Vec::new(),
                capture_execution_rects: Vec::new(),
                scene_command_topology_generation: 0,
                capture_metadata_generation: 0,
                cursor_vertices: Vec::new(),
                cursor_commands: Vec::new(),
                presentation_opacities: Vec::new(),
                cursor_presentation_opacities: Vec::new(),
                capture_cursor: None,
                presentation_visual_group_opacities: HashMap::new(),
                presentation_visual_group_clips: HashMap::new(),
                presentation_visual_group_owners: HashMap::new(),
                scene_visibility_plan: Vec::new(),
                checkpoint_command_surface_identities: HashMap::new(),
                scene_region_plan: geometry::SceneRegionPlan::default(),
                scene_region_cache: geometry::SceneRegionPlanCache::default(),
                effect_region_plan: geometry::SceneRegionPlan::default(),
                scene_cache_key: None,
                presented_scene_key: None,
                current_checkpoint_scene_causal_snapshot: None,
                frame_surface_signatures: Vec::new(),
                checkpoint_signature_scratch: Default::default(),
                checkpoint_command_arena: Default::default(),
                checkpoint_trim_deadline: None,
                presentation_owner_scratch: Default::default(),
                current_scene_damage: None,
                current_surface_damage: None,
                damage_tracker: EglOutputDamageTracker::with_cursor_image(cursor_image.clone()),
                repaint_planner,
                repaint_gpu_timer,
                active_output_framebuffer: None,
                active_output_texture: None,
                frame_stats: GlesSceneFrameStats::default(),
                capture_unattenuated_visual_group: None,
                capture_unclipped_presentation_owner: None,
                clear_transparent: false,
            },
            lifecycle,
            cursor_image,
            resources: RendererResourceState::new(egl_image_target_texture_2d),
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper: wallpaper::NativeWallpaper::new(),
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper_revision: wallpaper::WallpaperRevision::default(),
        })
    }

    #[cfg(test)]
    pub(in crate::egl_renderer) fn effect_execution_context(
        &mut self,
    ) -> EffectExecutionContext<'_> {
        let Self {
            gl,
            scene_state,
            effect_runtime,
            lifecycle,
            resources,
            ..
        } = self;
        let texture_sources = lifecycle.texture_sources(resources.texture_view());
        let output_target_space = lifecycle::LifecycleRenderTargetSpace::output(
            scene_state.current_size,
            scene_state.current_framebuffer_origin,
        );
        EffectExecutionContext::new(
            gl,
            scene_state,
            effect_runtime,
            texture_sources,
            output_target_space,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::egl_renderer) fn execute_effect_graph_with_overlays_config(
        &mut self,
        graph: &oblivion_one::effects::CompiledFrameGraph,
        framebuffer_origin: OutputFramebufferOrigin,
        repaint_plan: &RepaintPlan,
        demand: &oblivion_one::effects::EffectExecutionDemand,
        selection: &effects::EffectExecutionSelection,
        debug_config: effects::EffectDebugConfig,
        scene_replay_work_mode_override: Option<effects::SceneReplayWorkMode>,
    ) -> RendererResult<effects::EffectExecutionStats> {
        let Self {
            gl,
            cursor_image,
            scene_state,
            lifecycle,
            effect_runtime,
            resources,
            ..
        } = self;
        let output_target_space = lifecycle::LifecycleRenderTargetSpace::output(
            scene_state.current_size,
            framebuffer_origin,
        );
        frame::FramePipeline::new(
            gl,
            cursor_image,
            scene_state,
            lifecycle,
            effect_runtime,
            resources,
            output_target_space,
        )
        .execute_effect_graph_with_overlays_config(
            graph,
            framebuffer_origin,
            repaint_plan,
            demand,
            selection,
            debug_config,
            scene_replay_work_mode_override,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::egl_renderer) fn execute_effect_graph_with_terminal_replay(
        &mut self,
        graph: &oblivion_one::effects::CompiledFrameGraph,
        framebuffer_origin: OutputFramebufferOrigin,
        repaint_plan: &RepaintPlan,
        demand: &oblivion_one::effects::EffectExecutionDemand,
        selection: &effects::EffectExecutionSelection,
        debug_config: effects::EffectDebugConfig,
        scene_replay_work_mode_override: Option<effects::SceneReplayWorkMode>,
        terminal_replay: &mut effects::TerminalBoundaryReplayExecution,
    ) -> RendererResult<effects::EffectExecutionStats> {
        let Self {
            gl,
            cursor_image,
            scene_state,
            lifecycle,
            effect_runtime,
            resources,
            ..
        } = self;
        let output_target_space = lifecycle::LifecycleRenderTargetSpace::output(
            scene_state.current_size,
            framebuffer_origin,
        );
        frame::FramePipeline::new(
            gl,
            cursor_image,
            scene_state,
            lifecycle,
            effect_runtime,
            resources,
            output_target_space,
        )
        .execute_effect_graph_with_terminal_replay(
            graph,
            framebuffer_origin,
            repaint_plan,
            demand,
            selection,
            debug_config,
            scene_replay_work_mode_override,
            terminal_replay,
        )
    }

    pub(crate) const fn last_frame_stats(&self) -> GlesSceneFrameStats {
        self.scene_state.frame_stats
    }

    pub(crate) fn trace_render_fence_export_begin(&self) {
        self.effect_runtime.effect_trace.frame_boundary(
            "render_fence_export",
            "begin",
            FrameTraceSummary::default(),
        );
    }

    pub(crate) fn trace_render_fence_export_end(&self) {
        self.effect_runtime.effect_trace.frame_boundary(
            "render_fence_export",
            "end",
            FrameTraceSummary::default(),
        );
    }

    pub(crate) fn set_cursor_image(&mut self, cursor_image: Arc<CompositorCursorImage>) {
        self.cursor_image = cursor_image.clone();
        self.scene_state
            .damage_tracker
            .set_cursor_image(cursor_image);
        self.resources.mark_cursor_stale();
        self.scene_state.repaint_planner.invalidate();
    }

    /// Restore the complete state expected by ordinary scene drawing after an
    /// effect or other offscreen pass has changed GL state.
    #[cfg(test)]
    pub(crate) fn establish_ordinary_scene_state(&self) {
        self.establish_scene_state_for_framebuffer(self.scene_state.active_output_framebuffer);
    }

    #[cfg(test)]
    fn bind_active_output_framebuffer(&self) {
        unsafe {
            self.gl.bind_framebuffer(
                glow::FRAMEBUFFER,
                self.scene_state.active_output_framebuffer,
            );
        }
    }

    #[cfg(test)]
    fn presentation_clip_for_visual_group(
        &self,
        visual_group: Option<VisualGroupId>,
    ) -> Option<EglRect> {
        visual_group.and_then(|group| {
            self.scene_state
                .presentation_visual_group_clips
                .get(&group)
                .copied()
        })
    }

    #[cfg(test)]
    fn ensure_effect_quad(&mut self) -> RendererResult<(GlVertexArray, GlBuffer)> {
        self.effect_runtime.ensure_effect_quad(&self.gl)
    }

    #[cfg(test)]
    fn begin_effect_repaint(
        &mut self,
        plan: &RepaintPlan,
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> RendererResult<Vec<OutputRect>> {
        self.scene_state
            .begin_effect_repaint(&self.gl, plan, framebuffer_origin)
    }

    #[cfg(test)]
    fn establish_scene_state_for_framebuffer(&self, framebuffer: Option<glow::Framebuffer>) {
        self.scene_state
            .establish_scene_state_for_framebuffer(&self.gl, framebuffer);
    }

    pub(crate) fn renderer_info(&self) -> GlesRendererInfo {
        GlesRendererInfo {
            vendor: unsafe { self.gl.get_parameter_string(glow::VENDOR) },
            renderer: unsafe { self.gl.get_parameter_string(glow::RENDERER) },
            version: unsafe { self.gl.get_parameter_string(glow::VERSION) },
        }
    }

    #[allow(dead_code)] // Populated by the trusted registry reload boundary.
    pub(crate) fn set_effect_registry(&mut self, registry: EffectRegistry) {
        self.effect_runtime.set_registry(registry);
        self.invalidate_presented_damage_history();
    }

    /// Compile all custom modules at the active compositor GL boundary before
    /// making their complete validated generation visible to frame execution.
    #[allow(dead_code)]
    pub(crate) fn publish_effect_registry_generation(
        &mut self,
        generation: EffectRegistryGeneration,
    ) -> Result<(), RegistryReloadError> {
        self.effect_runtime
            .publish_registry_generation(&self.gl, generation)?;
        self.invalidate_presented_damage_history();
        Ok(())
    }

    /// Replace the built-in-only or already-compiled trusted program table for
    /// a material update. Material generations do not add shader modules, so
    /// the existing compiled shader cache remains valid.
    pub(crate) fn publish_material_effect_generation(
        &mut self,
        generation: &EffectRegistryGeneration,
    ) {
        self.effect_runtime.publish_material_generation(generation);
        self.invalidate_presented_damage_history();
    }

    #[allow(dead_code)]
    pub(crate) fn reload_trusted_effect_registry(
        &mut self,
        registry: &TrustedEffectRegistry,
        manifest: EffectManifest,
    ) -> Result<Arc<EffectRegistryGeneration>, RegistryReloadError> {
        reload_with_publisher(registry, manifest, self)
    }

    /// Render the current compositor scene into a private GLES target and
    /// return normalized top-left RGBA bytes. This operation deliberately
    /// never creates or touches a physical output buffer.
    pub(crate) fn capture_scene(
        &mut self,
        egl: &EglInstance,
        egl_display: egl::Display,
        request: EglSceneDrawRequest<'_>,
        framebuffer_origin: OutputFramebufferOrigin,
        include_cursor: bool,
    ) -> RendererResult<Vec<u8>> {
        self.capture_scene_with(
            egl,
            egl_display,
            request,
            framebuffer_origin,
            include_cursor,
            |renderer, framebuffer, dimensions, origin, preserve_alpha| {
                renderer.read_capture_pixels(framebuffer, dimensions, origin, preserve_alpha)
            },
        )
    }

    /// Render a window in isolation and copy it into an imported DMA-BUF
    /// without CPU readback. Both targets use top-left storage.
    pub(crate) fn capture_window_to_framebuffer(
        &mut self,
        egl: &EglInstance,
        egl_display: egl::Display,
        request: EglSceneDrawRequest<'_>,
        destination: glow::Framebuffer,
    ) -> RendererResult<()> {
        if request.window_preview.is_none() {
            return Err(
                io::Error::other("DMA-BUF window capture requires an isolated preview").into(),
            );
        }
        self.capture_scene_with(
            egl,
            egl_display,
            request,
            OutputFramebufferOrigin::TopLeftScanout,
            false,
            |renderer, framebuffer, dimensions, _, _| {
                screencopy_blit::blit_framebuffer_region(
                    &renderer.gl,
                    framebuffer,
                    destination,
                    screencopy_blit::ScreencopyBlitRegion {
                        x: 0,
                        y: 0,
                        width: dimensions.width,
                        height: dimensions.height,
                    },
                )
                .map_err(Into::into)
            },
        )
    }

    fn capture_scene_with<T>(
        &mut self,
        egl: &EglInstance,
        egl_display: egl::Display,
        mut request: EglSceneDrawRequest<'_>,
        framebuffer_origin: OutputFramebufferOrigin,
        include_cursor: bool,
        finish: impl Fn(
            &Self,
            glow::Framebuffer,
            crate::native_output::screen_capture::CaptureDimensions,
            OutputFramebufferOrigin,
            bool,
        ) -> RendererResult<T>,
    ) -> RendererResult<T> {
        let dimensions = crate::native_output::screen_capture::CaptureDimensions::checked(
            request.width,
            request.height,
        )?;
        let snapshot = CaptureRendererState::take(self);
        self.effect_runtime.capture_in_progress = true;
        self.lifecycle.begin_capture();
        let preserve_alpha = request.window_preview.is_some();
        self.scene_state.clear_transparent = preserve_alpha;

        request.current_damage = Some(OutputDamage::Full);
        // A private capture composites its own cursor (`include_cursor`).
        request.capture_cursor = None;
        if !include_cursor {
            request.client_cursor = None;
            request.visual_state.cursor = None;
        }

        let result = (|| {
            let texture = unsafe { self.gl.create_texture().map_err(io::Error::other)? };
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::GlTextureObject,
                None,
            );
            let framebuffer = match unsafe { self.gl.create_framebuffer() } {
                Ok(framebuffer) => framebuffer,
                Err(error) => {
                    unsafe { self.gl.delete_texture(texture) };
                    crate::gpu_residency::record_gpu_resource_retirement(
                        crate::gpu_residency::GpuResourceClass::GlTextureObject,
                        None,
                    );
                    return Err(io::Error::other(error).into());
                }
            };
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::FramebufferObject,
                None,
            );
            let backing_bytes = u64::from(dimensions.width)
                .saturating_mul(u64::from(dimensions.height))
                .saturating_mul(4);
            let setup_result = (|| {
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
                        dimensions.width as i32,
                        dimensions.height as i32,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(None),
                    );
                    crate::gpu_residency::record_gpu_resource_allocation(
                        crate::gpu_residency::GpuResourceClass::CaptureBacking,
                        Some(backing_bytes),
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
                }
                let status = unsafe { self.gl.check_framebuffer_status(glow::FRAMEBUFFER) };
                if status != glow::FRAMEBUFFER_COMPLETE {
                    return Err(io::Error::other(format!(
                        "screenshot framebuffer is incomplete: 0x{status:04x}"
                    ))
                    .into());
                }
                Ok::<(), Box<dyn Error>>(())
            })();

            let draw_result = setup_result.and_then(|()| {
                // A retained visual that was never rendered falls back to the
                // preview's live surfaces when it has any.
                if let Some(image) = request.window_preview
                    && let Some(payload_id) = image.retained_resource
                    && (self.lifecycle.resolved_visual_texture(payload_id).is_some()
                        || request.surfaces.is_empty())
                {
                    self.blit_retained_window_preview(
                        framebuffer,
                        payload_id,
                        image.retained_frame_uv,
                        image.width,
                        image.height,
                        framebuffer_origin,
                    )?;
                    return finish(
                        self,
                        framebuffer,
                        dimensions,
                        framebuffer_origin,
                        preserve_alpha,
                    );
                }
                self.draw_scene_to_target(
                    egl,
                    egl_display,
                    EglOutputRenderTarget {
                        framebuffer,
                        sampleable_texture: None,
                        width: dimensions.width,
                        height: dimensions.height,
                        buffer_age: BufferAge::Value(0),
                        framebuffer_origin,
                    },
                    request,
                )
                .and_then(|outcome| match outcome {
                    EglFrameOutcome::Rendered { commit, stats, .. } => {
                        self.discard_rendered(commit);
                        if stats.dmabuf_import_failures > 0 {
                            return Err(io::Error::other(
                                "screenshot scene contains a GLES-incompatible dmabuf",
                            )
                            .into());
                        }
                        if stats.missing_required_decoration_resources > 0 {
                            return Err(io::Error::other(
                                "screenshot scene is missing a required decoration resource",
                            )
                            .into());
                        }
                        finish(
                            self,
                            framebuffer,
                            dimensions,
                            framebuffer_origin,
                            preserve_alpha,
                        )
                    }
                    EglFrameOutcome::Skipped { .. } => {
                        Err(io::Error::other("screenshot scene render produced no frame").into())
                    }
                    EglFrameOutcome::LifecycleFallback { .. } => Err(io::Error::other(
                        "screenshot scene render fell back during lifecycle rendering",
                    )
                    .into()),
                })
            });

            unsafe {
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                self.gl.delete_framebuffer(framebuffer);
                self.gl.delete_texture(texture);
            }
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::FramebufferObject,
                None,
            );
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::GlTextureObject,
                None,
            );
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::CaptureBacking,
                Some(backing_bytes),
            );
            draw_result
        })();

        snapshot.restore(self);
        result
    }

    fn read_capture_pixels(
        &self,
        framebuffer: glow::Framebuffer,
        dimensions: crate::native_output::screen_capture::CaptureDimensions,
        origin: OutputFramebufferOrigin,
        preserve_alpha: bool,
    ) -> RendererResult<Vec<u8>> {
        let mut pixels = vec![0_u8; dimensions.payload_len];
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            self.gl.flush();
            self.gl.read_pixels(
                0,
                0,
                dimensions.width as i32,
                dimensions.height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
        }
        crate::native_output::screen_capture::normalize_rgba_readback(
            pixels,
            dimensions.width,
            dimensions.height,
            origin,
            preserve_alpha,
        )
        .map_err(Into::into)
    }

    fn blit_retained_window_preview(
        &self,
        target: glow::Framebuffer,
        payload_id: compositor::PresentationRetainedVisualPayloadId,
        frame_uv: [f64; 4],
        width: u32,
        height: u32,
        origin: OutputFramebufferOrigin,
    ) -> RendererResult<()> {
        let visual = self
            .lifecycle
            .resolved_visual_texture(payload_id)
            .ok_or_else(|| io::Error::other("minimized window visual is unavailable"))?;
        let texture = self
            .effect_runtime
            .effect_resources
            .texture(visual)
            .ok_or_else(|| io::Error::other("minimized window texture is unavailable"))?;
        let source = unsafe { self.gl.create_framebuffer().map_err(io::Error::other)? };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::FramebufferObject,
            None,
        );
        // Lifecycle visual textures have bottom-left storage even when the
        // scanout uses top-left coordinates. Never re-import released buffers.
        // Only the window frame is read: a CSD visual also holds the client's
        // shadow margins, which the Genie never shows either.
        let key_width = f64::from(visual.key.width);
        let key_height = f64::from(visual.key.height);
        let crop_x0 = (frame_uv[0] * key_width).round() as i32;
        let crop_x1 = ((frame_uv[2] * key_width).round() as i32).max(crop_x0 + 1);
        // Storage is bottom-left: the frame's top edge is the higher row.
        let crop_low = ((1.0 - frame_uv[3]) * key_height).round() as i32;
        let crop_high = (((1.0 - frame_uv[1]) * key_height).round() as i32).max(crop_low + 1);
        let (source_y0, source_y1) = match origin {
            OutputFramebufferOrigin::BottomLeft => (crop_low, crop_high),
            OutputFramebufferOrigin::TopLeftScanout => (crop_high, crop_low),
        };
        let result = (|| {
            unsafe {
                self.gl
                    .bind_framebuffer(glow::READ_FRAMEBUFFER, Some(source));
                self.gl.framebuffer_texture_2d(
                    glow::READ_FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );
                if self.gl.check_framebuffer_status(glow::READ_FRAMEBUFFER)
                    != glow::FRAMEBUFFER_COMPLETE
                {
                    return Err(
                        io::Error::other("minimized window framebuffer is incomplete").into(),
                    );
                }
                self.gl.disable(glow::SCISSOR_TEST);
                // Halve the image step by step before the final blit: one
                // linear blit from full size down to a Dock tile samples only
                // a few texels per output pixel and drops thin detail such as
                // text, so the tile would not match the Genie that lands in it.
                let mut read = source;
                let mut read_x = crop_x0;
                let mut read_width = crop_x1 - crop_x0;
                let mut read_height = crop_high - crop_low;
                let (mut y0, mut y1) = (source_y0, source_y1);
                let mut scratch: Vec<(glow::Framebuffer, glow::Texture)> = Vec::new();
                while read_width / 2 >= width as i32 && read_height / 2 >= height as i32 {
                    let next_width = (read_width / 2).max(1);
                    let next_height = (read_height / 2).max(1);
                    let texture = self.gl.create_texture().map_err(io::Error::other)?;
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    self.gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        next_width,
                        next_height,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(None),
                    );
                    self.gl.bind_texture(glow::TEXTURE_2D, None);
                    let framebuffer = self.gl.create_framebuffer().map_err(io::Error::other)?;
                    scratch.push((framebuffer, texture));
                    self.gl
                        .bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(framebuffer));
                    self.gl.framebuffer_texture_2d(
                        glow::DRAW_FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        Some(texture),
                        0,
                    );
                    self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
                    // Intermediate steps keep the source orientation.
                    self.gl.blit_framebuffer(
                        read_x,
                        y0.min(y1),
                        read_x + read_width,
                        y0.max(y1),
                        0,
                        0,
                        next_width,
                        next_height,
                        glow::COLOR_BUFFER_BIT,
                        glow::LINEAR,
                    );
                    read = framebuffer;
                    read_x = 0;
                    read_width = next_width;
                    read_height = next_height;
                    (y0, y1) = if y0 <= y1 {
                        (0, next_height)
                    } else {
                        (next_height, 0)
                    };
                }
                self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
                self.gl
                    .bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(target));
                self.gl.blit_framebuffer(
                    read_x,
                    y0,
                    read_x + read_width,
                    y1,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    glow::COLOR_BUFFER_BIT,
                    glow::LINEAR,
                );
                for (framebuffer, texture) in scratch {
                    self.gl.delete_framebuffer(framebuffer);
                    self.gl.delete_texture(texture);
                }
                let error = self.gl.get_error();
                if error != glow::NO_ERROR {
                    return Err(io::Error::other(format!(
                        "minimized preview blit failed: 0x{error:04x}"
                    ))
                    .into());
                }
            }
            Ok(())
        })();
        unsafe {
            self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            self.gl.delete_framebuffer(source);
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::FramebufferObject,
            None,
        );
        result
    }

    pub(crate) fn draw_scene(
        &mut self,
        egl: &EglInstance,
        egl_display: egl::Display,
        egl_surface: egl::Surface,
        request: EglSceneDrawRequest<'_>,
    ) -> RendererResult<EglFrameOutcome> {
        let buffer_age = query_egl_buffer_age(
            egl,
            egl_display,
            egl_surface,
            self.scene_state.repaint_planner.capabilities().buffer_age,
        );
        self.draw_scene_with_buffer_age(
            egl,
            egl_display,
            request,
            buffer_age,
            OutputFramebufferOrigin::BottomLeft,
            primary_coverage::PrimaryCoverage::Complete,
            OutputDamage::Empty,
        )
    }

    #[allow(dead_code)] // Wired by the explicit Atomic runtime integration task.
    pub(crate) fn draw_scene_to_target(
        &mut self,
        egl: &EglInstance,
        egl_display: egl::Display,
        target: EglOutputRenderTarget,
        request: EglSceneDrawRequest<'_>,
    ) -> RendererResult<EglFrameOutcome> {
        self.draw_scene_to_target_with_coverage(egl, egl_display, target, request,
            primary_coverage::PrimaryCoverage::Complete)
    }

    /// Experimental renderer boundary: a split result carries explicit
    /// incomplete-primary evidence. The runtime still rejects admission
    /// until required overlay ownership and repair continuation are wired.
    pub(crate) fn draw_scene_to_target_with_coverage(
        &mut self,
        egl: &EglInstance,
        egl_display: egl::Display,
        mut target: EglOutputRenderTarget,
        mut request: EglSceneDrawRequest<'_>,
        mut coverage: primary_coverage::PrimaryCoverage,
    ) -> RendererResult<EglFrameOutcome> {
        if !coverage.is_complete() {
            if !request.effects.is_empty() || !request.lifecycle.samples.is_empty()
                || request.window_preview.is_some() || request.capture_cursor.is_some()
                || request.client_cursor.is_some() || request.visual_state.cursor.is_some()
                || !request.external_overlay_surface_ids.is_empty()
                || request.special_workspace_dim.is_active()
                || !request.presentation_opacities.is_empty() || !request.presentation_clips.is_empty()
                || request.output_scale != 1.0 || self.effect_runtime.capture_in_progress
            {
                coverage = Default::default();
            }
        }
        // The slot's age is authoritative for the logical content lineage;
        // this table tracks the physical regions not drawn by its last split.
        // Unknown/failed content and complete-path recovery stay conservative.
        let old_holes = self.incomplete_primary_targets.iter()
            .find(|(fb,_)| *fb == target.framebuffer)
            .map_or(OutputDamage::Empty, |(_,holes)| holes.clone());
        if self.incomplete_target_tracking_overflow || old_holes == OutputDamage::Full
            || (coverage.is_complete() && old_holes != OutputDamage::Empty)
        {
            request.current_damage = Some(OutputDamage::Full);
            target.buffer_age = damage::BufferAge::Value(0);
        }
        let track_split = !coverage.is_complete() || old_holes != OutputDamage::Empty;
        if track_split {
            // Until the actual draw succeeds, do not trust any pixels.
            if let Some((_,holes)) = self.incomplete_primary_targets.iter_mut()
                .find(|(fb,_)| *fb == target.framebuffer)
            {
                *holes = OutputDamage::Full;
            } else if self.incomplete_primary_targets.len() < 8 {
                self.incomplete_primary_targets.push((target.framebuffer,OutputDamage::Full));
            } else {
                self.incomplete_target_tracking_overflow = true;
                request.current_damage = Some(OutputDamage::Full);
                target.buffer_age = damage::BufferAge::Value(0);
            }
        }
        request.width = target.width;
        request.height = target.height;
        let previous_output_framebuffer = self.scene_state.active_output_framebuffer;
        let previous_output_texture = self.scene_state.active_output_texture;
        self.scene_state.active_output_framebuffer = Some(target.framebuffer);
        self.scene_state.active_output_texture = target.sampleable_texture;
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(target.framebuffer));
            self.gl
                .viewport(0, 0, target.width as i32, target.height as i32);
        }
        let result = self.draw_scene_with_buffer_age(
            egl,
            egl_display,
            request,
            target.buffer_age,
            target.framebuffer_origin,
            coverage,
            old_holes,
        );
        if let Ok(EglFrameOutcome::Rendered { commit, .. }) = &result {
            if commit.primary_is_complete() {
                self.incomplete_primary_targets.retain(|(fb,_)| *fb != target.framebuffer);
            } else if let Some((_,holes)) = self.incomplete_primary_targets.iter_mut()
                .find(|(fb,_)| *fb == target.framebuffer)
            {
                *holes = commit.primary_coverage().missing_pixels();
            }
        }
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, previous_output_framebuffer);
        }
        self.scene_state.active_output_framebuffer = previous_output_framebuffer;
        self.scene_state.active_output_texture = previous_output_texture;
        result
    }

    fn draw_scene_with_buffer_age(
        &mut self,
        egl: &EglInstance,
        egl_display: egl::Display,
        request: EglSceneDrawRequest<'_>,
        buffer_age: BufferAge,
        framebuffer_origin: OutputFramebufferOrigin,
        primary_coverage: primary_coverage::PrimaryCoverage,
        previous_holes: OutputDamage,
    ) -> RendererResult<EglFrameOutcome> {
        #[cfg(feature = "wallpaper-runtime")]
        let (mut request, mut wallpaper_revision, mut wallpaper_dirty) = {
            let mut request = request;
            let mut revision = None;
            let mut dirty = false;
            let animate_lock = request
                .wallpaper_output
                .is_some_and(|(output, _, visible, _, _, locked)| {
                    locked && visible && wallpaper::published_visibility(output) == Some(true)
                });
            if request.window_preview.is_none() && !self.effect_runtime.capture_in_progress {
                let locked = request.wallpaper_output.is_some_and(|(_, _, _, _, _, locked)| locked);
                if self.resources.set_lock_wallpaper(locked, animate_lock) {
                    self.note_wallpaper_content_changed(true);
                    self.invalidate_presented_damage_history();
                    request.current_damage = Some(OutputDamage::Full);
                }
            }
            if let Some((output, paper, visible, refresh_millihz, _, lock_backdrop)) = request.wallpaper_output
                && crate::egl_renderer::wallpaper::provider_may_render()
                && request.window_preview.is_none()
                && !self.effect_runtime.capture_in_progress
            {
                let keep_playing = !lock_backdrop && !visible
                    && crate::egl_renderer::wallpaper::managed::continue_fullscreen(output);
                let policy_visible = if wallpaper::managed::active() {
                    wallpaper::published_visibility(output).unwrap_or(visible || keep_playing)
                } else { visible || keep_playing };
                let playback_visible = if lock_backdrop { animate_lock } else { policy_visible };
                self.wallpaper.set_output(output, playback_visible, refresh_millihz);
                self.wallpaper.set_background(keep_playing || lock_backdrop);
                let previous_layer = self
                    .resources
                    .wallpaper_pixel_source()
                    .map(|(layer, _)| layer);
                let surface_changed = self.resources.set_wallpaper_surface(paper);
                let changed = self.wallpaper.pump(
                    egl,
                    egl_display,
                    &self.gl,
                    (request.width, request.height),
                );
                let texture = if lock_backdrop {
                    self.wallpaper.lock_texture()
                } else {
                    self.wallpaper.texture()
                };
                let texture_changed = self.resources.set_wallpaper_texture(texture);
                if changed || surface_changed || texture_changed {
                    self.note_wallpaper_content_changed(
                        previous_layer
                            != self
                                .resources
                                .wallpaper_pixel_source()
                                .map(|(layer, _)| layer),
                    );
                }
            }
            if request.window_preview.is_none() && !self.effect_runtime.capture_in_progress
                && static_wallpaper::enabled() {
                let (paper, visible) = request.wallpaper_output.map_or((None,false),|(_,paper,visible,_,_,locked)| {
                    if locked { (None, true) } else { (paper, visible) }
                });
                if self.resources.sync_static_wallpaper(&self.gl,egl,egl_display,
                    (request.width,request.height),paper,visible) {
                    self.note_wallpaper_content_changed(true);
                    self.invalidate_presented_damage_history();
                }
            }
            // Provider discovery may remove wallpaper_output before the
            // previously imported source's last damage debt is presented.
            if (request.wallpaper_output.is_some() || self.wallpaper_revision.needs_damage())
                && request.window_preview.is_none()
                && !self.effect_runtime.capture_in_progress
            {
                dirty = self.wallpaper_revision.needs_damage();
                revision = Some(self.wallpaper_revision.current());
            }
            (request, revision, dirty)
        };
        #[cfg(feature = "wallpaper-runtime")]
        if request.window_preview.is_none()
            && !self.effect_runtime.capture_in_progress
            && (self.scene_state.wallpaper_color.is_some() || wallpaper_color::enabled())
        {
            let value = wallpaper_color::current();
            let active = if value == wallpaper_color::Adjustment::default() {
                None
            } else {
                request.wallpaper_output.and_then(|(_, paper, _, _, _, _)| {
                    let layer = self.resources.wallpaper_color_layer(paper)?;
                    Some(wallpaper_color::Active { layer, value })
                })
            };
            if self.scene_state.wallpaper_color != active {
                self.scene_state.wallpaper_color = active;
                self.invalidate_presented_damage_history();
                request.current_damage = Some(OutputDamage::Full);
                // Color changes alter causal pixels even without a client commit.
                if self.resources.wallpaper_pixel_source().is_some() {
                    self.note_wallpaper_content_changed(false);
                    wallpaper_revision = Some(self.wallpaper_revision.current());
                    wallpaper_dirty = true;
                }
            }
        }
        #[cfg(feature = "wallpaper-runtime")]
        let wallpaper_full_damage = self.wallpaper_revision.needs_full_damage();
        // No EGL binding changes occur inside the frame pipeline.
        let _context_scope = gl_dedup::begin_frame_context();
        let Self {
            gl,
            cursor_image,
            scene_state,
            lifecycle,
            effect_runtime,
            resources,
            ..
        } = self;
        let output_target_space = lifecycle::LifecycleRenderTargetSpace::output(
            (request.width, request.height),
            framebuffer_origin,
        );
        #[cfg(feature = "wallpaper-runtime")]
        let native_static_background = resources.has_native_static_background()
            && request.window_preview.is_none() && !effect_runtime.capture_in_progress;
        let pipeline = frame::FramePipeline::new(
            gl,
            cursor_image,
            scene_state,
            lifecycle,
            effect_runtime,
            resources,
            output_target_space,
        );
        #[cfg(feature = "wallpaper-runtime")]
        let pipeline = {
            let mut pipeline = pipeline;
            pipeline.set_wallpaper_dirty(wallpaper_dirty, wallpaper_full_damage);
            pipeline
        };
        let outcome = pipeline.render(egl, egl_display, request, buffer_age, framebuffer_origin, primary_coverage, previous_holes);
        #[cfg(feature = "wallpaper-runtime")]
        let outcome = outcome.map(|mut outcome| {
            if let EglFrameOutcome::Rendered { commit, stats, .. } = &mut outcome {
                commit.wallpaper_revision = wallpaper_revision;
                stats.native_static_background = native_static_background;
            }
            outcome
        });
        outcome
    }

    pub(crate) fn commit_presented(
        &mut self,
        frame: EglSceneFrameCommit,
        presented_transition_damage: OutputDamage,
    ) {
        #[cfg(feature="wallpaper-runtime")]
        if frame.wallpaper_revision==Some(self.wallpaper_revision.current()){
            self.wallpaper.commit_presented();
        }
        // Physical snapshots track Wayland surfaces, not the external
        // producer. Record the native transition in the same age journal
        // only after the matching output frame has actually presented.
        #[cfg(feature = "wallpaper-runtime")]
        let presented_transition_damage = if frame
            .wallpaper_revision
            .is_some_and(|revision| self.wallpaper_revision.commit_presented(revision))
        {
            // A queued render may have been based on another predecessor.
            // Regional wallpaper evidence is valid only for the same
            // confirmed scene identity and an actual render-time debt.
            if self.scene_state.presented_scene_key == Some(frame.scene_key) {
                let (width, height) = (frame.scene_key.width, frame.scene_key.height);
                presented_transition_damage.union(
                    frame.wallpaper_damage.clone().unwrap_or(OutputDamage::Full),
                    width,
                    height,
                )
            } else {
                OutputDamage::Full
            }
        } else {
            presented_transition_damage
        };
        self.scene_state
            .repaint_planner
            .commit_presented_transition(presented_transition_damage);
        self.scene_state
            .damage_tracker
            .commit_presented(frame.damage_state);
        self.scene_state.presented_scene_key = Some(frame.scene_key);
        self.scene_state.frame_stats.history_depth =
            self.scene_state.repaint_planner.history_depth();
    }

    #[cfg(test)]
    pub(crate) fn promote_checkpoint_cache_causal_state(
        &mut self,
        graph: &oblivion_one::effects::CompiledFrameGraph,
    ) {
        let Self {
            scene_state,
            effect_runtime,
            ..
        } = self;
        frame::promote_checkpoint_cache_causal_state(scene_state, effect_runtime, graph);
    }

    pub(crate) fn discard_rendered(&mut self, frame: EglSceneFrameCommit) {
        self.scene_state
            .repaint_planner
            .discard_rendered(&frame.repaint_plan);
        self.effect_runtime
            .effect_resources
            .invalidate_checkpoint_capture_contents();
    }

    pub(crate) fn frame_swap_failed(&mut self) {
        self.scene_state.repaint_planner.swap_failed();
        self.scene_state.repaint_gpu_timer.invalidate();
        self.scene_state.frame_stats.history_depth = 0;
    }

    #[cfg(test)]
    fn draw_command_batch(
        &mut self,
        scene: bool,
        scissor: Option<OutputRect>,
    ) -> RendererResult<()> {
        self.effect_execution_context()
            .draw_command_batch(scene, scissor)
    }

    #[cfg(test)]
    #[cfg(test)]
    #[allow(dead_code, reason = "Reserved for diagnostic tests")]
    fn draw_command_batch_with_visibility(
        &mut self,
        scene: bool,
        scissor: Option<OutputRect>,
        plan_scene_visibility: bool,
    ) -> RendererResult<()> {
        self.effect_execution_context()
            .draw_command_batch_with_visibility(scene, scissor, plan_scene_visibility)
    }

    #[cfg(test)]
    #[cfg(test)]
    fn draw_command_batch_with_visibility_and_range(
        &mut self,
        scene: bool,
        scissor: Option<OutputRect>,
        plan_scene_visibility: bool,
        command_range: Option<(usize, usize)>,
        use_visibility_plan: bool,
    ) -> RendererResult<()> {
        self.effect_execution_context()
            .draw_command_batch_with_visibility_and_range(
                scene,
                scissor,
                plan_scene_visibility,
                command_range,
                use_visibility_plan,
            )
    }

    pub(crate) fn destroy(&mut self, egl: &EglInstance, egl_display: egl::Display) {
        #[cfg(feature = "wallpaper-runtime")]
        {
            self.resources.set_wallpaper_texture(None);
            self.wallpaper.destroy(egl, egl_display, &self.gl);
        }
        self.resources.destroy(&self.gl, egl, egl_display);
        self.lifecycle
            .release_all_visual_resources(&mut self.effect_runtime);
        self.effect_runtime.destroy_persistent_resources(&self.gl);

        self.lifecycle.destroy_gl_resources(&self.gl);
        self.scene_state.destroy_gl_resources(&self.gl);
        self.effect_runtime.destroy_programs(&self.gl);
    }
}

fn effect_region_from_output_damage(
    damage: &OutputDamage,
    width: u32,
    height: u32,
) -> EffectRegion {
    match damage {
        OutputDamage::Empty => EffectRegion::empty(),
        OutputDamage::Full => EffectRegion::from_rect(
            EffectRect::new(0, 0, width, height).expect("renderer dimensions are valid"),
        ),
        OutputDamage::Rects(rects) => {
            let mut region = EffectRegion::empty();
            for rect in rects {
                if let Some(effect_rect) = EffectRect::new(rect.x, rect.y, rect.width, rect.height)
                {
                    region.push(effect_rect);
                }
            }
            region
        }
    }
}

fn repaint_plan_output_rects(plan: &RepaintPlan, width: u32, height: u32) -> Vec<OutputRect> {
    match plan.mode {
        RepaintMode::Skip => Vec::new(),
        RepaintMode::Full => vec![OutputRect::new(0, 0, width, height)],
        RepaintMode::Partial => match &plan.repair_damage {
            OutputDamage::Empty => Vec::new(),
            OutputDamage::Full => vec![OutputRect::new(0, 0, width, height)],
            OutputDamage::Rects(rects) => rects.clone(),
        },
    }
}

impl EffectGenerationPublisher for GlesSceneRenderer {
    fn publish_effect_generation(
        &mut self,
        generation: EffectRegistryGeneration,
    ) -> Result<(), RegistryReloadError> {
        self.publish_effect_registry_generation(generation)
    }
}

#[cfg(test)]
pub(super) mod tests;

/// Runtime full-repaint switch (`astreactl effects retained full=on|off`).
pub(crate) fn set_force_full_repaint(full: bool) {
    damage::FORCE_FULL_REPAINT.store(full, std::sync::atomic::Ordering::Relaxed);
}

static DMABUF_RELEASE_AT_LAST_USE_DISABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Runtime A/B switch (`astreactl effects retained release=early|present`)
/// for releasing superseded client DMA-BUFs at their last use.
pub(crate) fn set_dmabuf_release_at_last_use(enabled: bool) {
    DMABUF_RELEASE_AT_LAST_USE_DISABLED.store(!enabled, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn dmabuf_release_at_last_use_enabled() -> bool {
    !DMABUF_RELEASE_AT_LAST_USE_DISABLED.load(std::sync::atomic::Ordering::Relaxed)
}
