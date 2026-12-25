use super::super::gpu_timing::{
    CaptureTimingMetadata, CheckpointReplayCommandExecutionSpan,
    CheckpointReplayCommandTimingContext, CheckpointReplayCommandTimingMetadata, GraphTimingScope,
    PassTimingSpan, PassTimingWork, ReplayCommandBufferMatch, ReplayCommandLayerIdentity,
    ReplayCommandSampling,
};
use super::*;
use crate::egl_renderer::GlProgram;
use glow::HasContext;

#[derive(Clone, Copy)]
enum RegionPlanScissorMode {
    Framebuffer(OutputFramebufferOrigin),
    CaptureTarget {
        framebuffer_origin: OutputFramebufferOrigin,
        target_domain: EffectRect,
        target_size: (u32, u32),
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CaptureTargetGlScissor {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// Convert a logical top-left output-space clip to a capture-local GL scissor.
/// The offscreen capture framebuffer always uses GL's bottom-left origin, so
/// its own height and the translated capture domain determine the conversion;
/// the output framebuffer origin does not.
fn capture_target_gl_scissor_for_output_clip(
    output_clip: OutputRect,
    capture_domain: OutputRect,
    target_size: (u32, u32),
) -> Option<CaptureTargetGlScissor> {
    let clipped_output = intersect_output_rect(output_clip, capture_domain)?;
    let capture_local_top_left = OutputRect::new(
        clipped_output.x.checked_sub(capture_domain.x)?,
        clipped_output.y.checked_sub(capture_domain.y)?,
        clipped_output.width,
        clipped_output.height,
    );
    let target_bounds = OutputRect::new(0, 0, target_size.0, target_size.1);
    let capture_local_top_left = intersect_output_rect(capture_local_top_left, target_bounds)?;
    let target_height = i32::try_from(target_size.1).ok()?;
    let height = i32::try_from(capture_local_top_left.height).ok()?;
    let y = target_height.checked_sub(capture_local_top_left.y.checked_add(height)?)?;
    Some(CaptureTargetGlScissor {
        x: capture_local_top_left.x,
        y,
        width: i32::try_from(capture_local_top_left.width).ok()?,
        height,
    })
}

/// Draw-only snapshot across mutable renderer calls (including nested lifecycle
/// rendering). Opaque geometry stays owned by the scene; drawing only needs
/// its whole-quad coverage predicate. No heap allocation or retained borrow.
#[derive(Clone, Copy)]
struct SceneDrawSnapshot {
    surface_alpha: f32,
    layer: EglDrawLayer,
    visual_group: Option<VisualGroupId>,
    bounds: EglRect,
    corner_mask: Option<crate::egl_renderer::geometry::EglCornerMask>,
    shadow_mask: Option<crate::egl_renderer::geometry::EglShadowMask>,
    vertex_start: u32,
    vertex_count: u32,
    sampling: SurfaceSampling,
    opaque: bool,
}

impl From<&EglDrawCommand> for SceneDrawSnapshot {
    fn from(command: &EglDrawCommand) -> Self {
        Self {
            surface_alpha: command.surface_alpha,
            layer: command.layer,
            visual_group: command.visual_group,
            bounds: command.bounds,
            corner_mask: command.corner_mask,
            shadow_mask: command.shadow_mask,
            vertex_start: command.vertex_start,
            vertex_count: command.vertex_count,
            sampling: command.sampling,
            opaque: command.opaque_region_covers_bounds(),
        }
    }
}

/// State proven by this batch only. Nested draws invalidate it; no state is
/// assumed to survive an independent scene/capture/overlay batch.
#[derive(Default)]
struct SceneBatchGlState {
    texture: Option<(glow::Texture, i32, bool)>,
    opacity: Option<u32>,
    corner: Option<Option<[u32; 5]>>,
    shadow: Option<Option<[u32; 11]>>,
    blend: Option<bool>,
}

#[derive(Default)]
struct PendingSceneDraw(Option<(u32, u32)>);

impl PendingSceneDraw {
    fn contiguous(&self, start: u32) -> bool {
        self.0
            .is_some_and(|(first, count)| first.checked_add(count) == Some(start))
    }

    fn append(&mut self, start: u32, count: u32) {
        if let Some((_, pending)) = &mut self.0 {
            *pending += count;
        } else {
            self.0 = Some((start, count));
        }
    }

    fn flush(&mut self, gl: &glow::Context) -> usize {
        if let Some((start, count)) = self.0.take() {
            unsafe {
                gl.draw_arrays(glow::TRIANGLES, start as i32, count as i32);
            }
            1
        } else {
            0
        }
    }
}

impl SceneBatchGlState {
    fn invalidate(&mut self) {
        *self = Self::default();
    }

    /// Texture parameters belong to the texture object, not the draw. Only
    /// consecutive uses are trusted, so no texture-lifetime cache is needed.
    fn texture_changes(
        &mut self,
        texture: glow::Texture,
        filter: i32,
        opaque: bool,
    ) -> (bool, bool, bool) {
        let bind = self.texture.is_none_or(|old| old.0 != texture);
        let filter_changed = bind || self.texture.is_some_and(|old| old.1 != filter);
        let alpha_changed = bind || self.texture.is_some_and(|old| old.2 != opaque);
        self.texture = Some((texture, filter, opaque));
        (bind, filter_changed, alpha_changed)
    }

    fn set_blend(&mut self, gl: &glow::Context, enabled: bool) {
        if Self::changed(&mut self.blend, enabled) {
            unsafe {
                if enabled {
                    gl.enable(glow::BLEND);
                } else {
                    gl.disable(glow::BLEND);
                }
            }
        }
    }

    fn changed<T: Eq>(cached: &mut Option<T>, value: T) -> bool {
        if cached.as_ref() == Some(&value) {
            false
        } else {
            *cached = Some(value);
            true
        }
    }
}

/// Samplers are scoped to ordinary 2D draws; nested and external draws must
/// retain their own texture-object parameters.
struct SceneSamplerBinding<'a> {
    gl: &'a glow::Context,
    samplers: Option<[glow::Sampler; 2]>,
    bound: Option<glow::Sampler>,
}

impl<'a> SceneSamplerBinding<'a> {
    fn new(gl: &'a glow::Context, samplers: Option<[glow::Sampler; 2]>) -> Self {
        Self {
            gl,
            samplers,
            bound: None,
        }
    }

    fn select(&mut self, filter: i32, allowed: bool) -> bool {
        let sampler = self
            .samplers
            .filter(|_| allowed)
            .map(|pair| pair[usize::from(filter == glow::LINEAR as i32)]);
        if self.bound != sampler {
            unsafe {
                self.gl.bind_sampler(0, sampler);
            }
            self.bound = sampler;
        }
        sampler.is_some()
    }
}

impl Drop for SceneSamplerBinding<'_> {
    fn drop(&mut self) {
        self.select(0, false);
    }
}

/// A scoped specialized program, never active during capture or nested draws.
struct SceneShaderBinding<'a> {
    gl: &'a glow::Context,
    generic: GlProgram,
    plain: Option<(GlProgram, glow::UniformLocation)>,
    active: bool,
}

impl<'a> SceneShaderBinding<'a> {
    fn new(
        gl: &'a glow::Context,
        generic: GlProgram,
        plain: Option<(GlProgram, glow::UniformLocation)>,
    ) -> Self {
        Self {
            gl,
            generic,
            plain,
            active: false,
        }
    }

    fn select(&mut self, plain: bool) -> bool {
        let selected = self.plain.is_some() && plain;
        if self.active == selected {
            return false;
        }
        let program = if selected {
            self.plain.as_ref().unwrap().0
        } else {
            self.generic
        };
        unsafe {
            self.gl.use_program(Some(program));
        }
        self.active = selected;
        true
    }
}

impl Drop for SceneShaderBinding<'_> {
    fn drop(&mut self) {
        self.select(false);
    }
}

fn rectangular_uv_basis(vertices: &[EglTexturedVertex]) -> Option<([f32; 2], [f32; 2])> {
    let [tl, bl, br, tl2, br2, tr] = vertices else {
        return None;
    };
    let same =
        |a: &EglTexturedVertex, b: &EglTexturedVertex| a.position == b.position && a.uv == b.uv;
    if !same(tl, tl2)
        || !same(br, br2)
        || tl.position[0] != bl.position[0]
        || tr.position[0] != br.position[0]
        || tl.position[1] != tr.position[1]
        || bl.position[1] != br.position[1]
    {
        return None;
    }
    let dx = tr.position[0] - tl.position[0];
    let dy = bl.position[1] - tl.position[1];
    if dx <= 0.0 || dy == 0.0 || !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    let mut uv_dx = [0.0; 2];
    let mut uv_dy = [0.0; 2];
    for i in 0..2 {
        if (br.uv[i] - (tr.uv[i] + bl.uv[i] - tl.uv[i])).abs() > 1e-6 {
            return None;
        }
        uv_dx[i] = (tr.uv[i] - tl.uv[i]) / dx;
        uv_dy[i] = (bl.uv[i] - tl.uv[i]) / dy;
        if !uv_dx[i].is_finite() || !uv_dy[i].is_finite() {
            return None;
        }
    }
    Some((uv_dx, uv_dy))
}

/// Temporary borrowed access to the renderer's authoritative scene and effect
/// owners. It never owns or clones GL resources, scene commands, or caches.
pub(in crate::egl_renderer) struct EffectExecutionContext<'a> {
    pub(super) gl: &'a glow::Context,
    pub(super) scene: &'a mut SceneRenderState,
    pub(super) runtime: &'a mut EffectRuntime,
    sources: SceneTextureSources<'a>,
    pub(super) output_target_space: crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace,
    lifecycle_dispatch: Option<crate::egl_renderer::lifecycle::LifecycleReplayDispatcher<'a>>,
}

impl<'a> EffectExecutionContext<'a> {
    pub(in crate::egl_renderer) fn new(
        gl: &'a glow::Context,
        scene: &'a mut SceneRenderState,
        runtime: &'a mut EffectRuntime,
        sources: SceneTextureSources<'a>,
        output_target_space: crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace,
    ) -> Self {
        Self::new_with_lifecycle_dispatch(gl, scene, runtime, sources, output_target_space, None)
    }

    pub(in crate::egl_renderer) fn new_with_lifecycle_dispatch(
        gl: &'a glow::Context,
        scene: &'a mut SceneRenderState,
        runtime: &'a mut EffectRuntime,
        sources: SceneTextureSources<'a>,
        output_target_space: crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace,
        lifecycle_dispatch: Option<crate::egl_renderer::lifecycle::LifecycleReplayDispatcher<'a>>,
    ) -> Self {
        scene.ensure_capture_command_metadata();
        runtime
            .shader_overrides
            .poll(gl, &mut runtime.effect_shaders);
        Self {
            gl,
            scene,
            runtime,
            sources,
            output_target_space,
            lifecycle_dispatch,
        }
    }

    pub(super) fn disable_lifecycle_replay(&mut self) {
        self.lifecycle_dispatch = None;
    }

    fn dispatch_lifecycle_overlay(
        &mut self,
        identity: oblivion_one::presentation_animation::PresentationRetainedVisualIdentity,
        scissor: Option<OutputRect>,
        target_space: crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace,
        count_diagnostic_draws: bool,
    ) -> RendererResult<usize> {
        let Some(dispatcher) = self.lifecycle_dispatch.as_mut() else {
            return Ok(0);
        };
        let (result, diagnostic_draw_calls) = {
            let mut lifecycle_context = crate::egl_renderer::lifecycle::LifecycleRenderContext::new_with_diagnostic_draw_counter(
                self.gl,
                self.scene,
                self.runtime,
                self.sources.ordinary,
                target_space,
                count_diagnostic_draws,
            );
            let result = dispatcher.draw_marker(&mut lifecycle_context, identity, scissor);
            (result, lifecycle_context.diagnostic_draw_calls)
        };
        let resume_program = match target_space {
            crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::Output { .. } => {
                self.scene.program
            }
            crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::Capture { .. } => {
                self.runtime.capture_program
            }
        };
        unsafe {
            self.gl.use_program(Some(resume_program));
            self.gl.active_texture(glow::TEXTURE0);
            self.gl
                .bind_vertex_array(Some(self.scene.scene_vertex_array));
            self.gl.enable(glow::BLEND);
            self.gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
        }
        result.map(|()| diagnostic_draw_calls)
    }

    pub(super) fn texture_for_layer(&self, layer: EglDrawLayer) -> Option<glow::Texture> {
        self.sources
            .texture_for_layer(layer, &self.runtime.effect_resources)
    }

    fn begin_checkpoint_command_timing(
        &mut self,
        context: &mut CheckpointReplayCommandTimingContext,
        command: &SceneDrawSnapshot,
        command_index: usize,
        planned_clip_count: usize,
    ) -> Option<CheckpointReplayCommandExecutionSpan> {
        let (layer, layer_id) = match command.layer {
            EglDrawLayer::Surface(surface_id) => {
                (ReplayCommandLayerIdentity::Surface, u64::from(surface_id))
            }
            EglDrawLayer::Solid(color) => {
                let id = match color {
                    oblivion_one::compositor::ServerFrameColor::OutputBackground => 1,
                    oblivion_one::compositor::ServerFrameColor::XwaylandBacking => 2,
                    oblivion_one::compositor::ServerFrameColor::Border => 3,
                    oblivion_one::compositor::ServerFrameColor::Titlebar => 4,
                    oblivion_one::compositor::ServerFrameColor::Separator => 5,
                };
                (ReplayCommandLayerIdentity::Solid, id)
            }
            EglDrawLayer::SolidRgba(color) => {
                (ReplayCommandLayerIdentity::SolidRgba, u64::from(color))
            }
            EglDrawLayer::DecorationAsset(asset_id) => {
                (ReplayCommandLayerIdentity::DecorationAsset, asset_id)
            }
            EglDrawLayer::LifecycleOverlay(identity) => (
                ReplayCommandLayerIdentity::LifecycleOverlay,
                identity.scene_node_id().get(),
            ),
            EglDrawLayer::LifecycleResolvedVisual(payload_id) => (
                ReplayCommandLayerIdentity::LifecycleResolvedVisual,
                payload_id.get(),
            ),
            EglDrawLayer::ResizeMorph(root) => {
                (ReplayCommandLayerIdentity::ResizeMorph, u64::from(root))
            }
            EglDrawLayer::Cursor => (ReplayCommandLayerIdentity::Cursor, 0),
        };
        let (surface, resource, buffer_match) = match command.layer {
            EglDrawLayer::Surface(surface_id) => {
                let Some(surface) = self
                    .scene
                    .checkpoint_command_surface_identities
                    .get(&surface_id)
                    .copied()
                else {
                    self.runtime
                        .effect_gpu_profiler
                        .invalidate_checkpoint_replay_command_attribution(context.scope);
                    return None;
                };
                let Some(resource) = self
                    .sources
                    .ordinary
                    .surface_diagnostic_identity(surface_id)
                else {
                    self.runtime
                        .effect_gpu_profiler
                        .invalidate_checkpoint_replay_command_attribution(context.scope);
                    return None;
                };
                let buffer_match = if surface.buffer_source
                    == crate::egl_renderer::resources::SurfaceBufferSourceDiagnostic::Dmabuf
                {
                    if resource.resource_dmabuf_backed
                        && resource.resource_dmabuf_buffer_id == surface.buffer_id
                    {
                        ReplayCommandBufferMatch::Match
                    } else {
                        ReplayCommandBufferMatch::Mismatch
                    }
                } else if resource.resource_dmabuf_backed {
                    ReplayCommandBufferMatch::Mismatch
                } else {
                    ReplayCommandBufferMatch::NotApplicable
                };
                (Some(surface), Some(resource), buffer_match)
            }
            _ => (None, None, ReplayCommandBufferMatch::NotApplicable),
        };
        let metadata = CheckpointReplayCommandTimingMetadata {
            owner_pass_id: context.owner_pass_id,
            owner_instance_id: context.owner_instance_id,
            owner_kind: context.owner_kind,
            checkpoint_count: context.checkpoint_count,
            command_index,
            layer,
            layer_id,
            sampling: match command.sampling {
                SurfaceSampling::ExactNearest => ReplayCommandSampling::ExactNearest,
                SurfaceSampling::ScaledLinear => ReplayCommandSampling::ScaledLinear,
            },
            planned_clip_count,
            draw_calls: 0,
            vertex_count: command.vertex_count,
            surface,
            resource,
            surface_resource_buffer_match: buffer_match,
        };
        let timing = self
            .runtime
            .effect_gpu_profiler
            .begin_checkpoint_replay_command(self.gl, context, metadata)?;
        Some(CheckpointReplayCommandExecutionSpan { timing, metadata })
    }

    fn end_checkpoint_command_timing(
        &mut self,
        span: CheckpointReplayCommandExecutionSpan,
        draw_calls: usize,
    ) {
        self.runtime
            .effect_gpu_profiler
            .end_checkpoint_replay_command(self.gl, span.timing, draw_calls);
    }

    /// Whether the capture program is the one bound right now. Uniform
    /// locations belong to one program, so the scene draw must pick them by
    /// the program actually in use: a screenshot draws the scene with the
    /// ordinary scene program even though a capture is in progress.
    fn capture_program_bound(&self) -> bool {
        let current = crate::egl_renderer::gl_dedup::frame_bound_program().or_else(|| {
            u32::try_from(unsafe { self.gl.get_parameter_i32(glow::CURRENT_PROGRAM) }).ok()
        });
        current == Some(self.runtime.capture_program.0.get())
    }

    pub(super) fn capture_uniform_location(&mut self, name: &str) -> Option<glow::UniformLocation> {
        self.runtime.capture_uniform_location(self.gl, name)
    }

    /// Uniform locations for the window corner mask in whichever program the
    /// scene draw is currently using.
    fn corner_uniform_locations(
        &mut self,
        capture: bool,
    ) -> (Option<glow::UniformLocation>, Option<glow::UniformLocation>) {
        if capture {
            (
                self.capture_uniform_location("u_corner_rect"),
                self.capture_uniform_location("u_corner_radius"),
            )
        } else {
            (
                self.scene.corner_rect_location.clone(),
                self.scene.corner_radius_location.clone(),
            )
        }
    }

    fn set_corner_mask_uniforms(
        &self,
        locations: &(Option<glow::UniformLocation>, Option<glow::UniformLocation>),
        mask: Option<crate::egl_renderer::geometry::EglCornerMask>,
    ) {
        let (rect, radius) = locations;
        unsafe {
            if let (Some(mask), Some(rect)) = (mask, rect.as_ref()) {
                self.gl.uniform_4_f32(
                    Some(rect),
                    mask.center[0],
                    mask.center[1],
                    mask.half[0],
                    mask.half[1],
                );
            }
            if let Some(radius) = radius.as_ref() {
                self.gl
                    .uniform_1_f32(Some(radius), mask.map_or(0.0, |mask| mask.radius));
            }
        }
    }

    /// Uniform locations for the window drop shadow in whichever program the
    /// scene draw is currently using: shadow box, shadow window, parameters.
    fn shadow_uniform_locations(&mut self, capture: bool) -> [Option<glow::UniformLocation>; 3] {
        if capture {
            [
                self.capture_uniform_location("u_shadow_box"),
                self.capture_uniform_location("u_shadow_window"),
                self.capture_uniform_location("u_shadow_params"),
            ]
        } else {
            [
                self.scene.shadow_box_location.clone(),
                self.scene.shadow_window_location.clone(),
                self.scene.shadow_params_location.clone(),
            ]
        }
    }

    /// Sets the complete shadow state on a batch cache miss, including the
    /// disabled state, so a shadow never leaks into the next draw.
    fn set_shadow_uniforms(
        &self,
        locations: &[Option<glow::UniformLocation>; 3],
        shadow: Option<crate::egl_renderer::geometry::EglShadowMask>,
    ) {
        let [box_location, window_location, params_location] = locations;
        unsafe {
            if let (Some(shadow), Some(location)) = (shadow, box_location.as_ref()) {
                self.gl.uniform_4_f32(
                    Some(location),
                    shadow.shadow_center[0],
                    shadow.shadow_center[1],
                    shadow.shadow_half[0],
                    shadow.shadow_half[1],
                );
            }
            if let (Some(shadow), Some(location)) = (shadow, window_location.as_ref()) {
                self.gl.uniform_4_f32(
                    Some(location),
                    shadow.window_center[0],
                    shadow.window_center[1],
                    shadow.window_half[0],
                    shadow.window_half[1],
                );
            }
            if let Some(location) = params_location.as_ref() {
                let (radius, range, power, enabled) =
                    shadow.map_or((0.0, 0.0, 0.0, 0.0), |s| (s.radius, s.range, s.power, 1.0));
                self.gl
                    .uniform_4_f32(Some(location), radius, range, power, enabled);
            }
        }
    }

    pub(super) fn ensure_effect_quad(
        &mut self,
    ) -> RendererResult<(glow::VertexArray, glow::Buffer)> {
        self.runtime.ensure_effect_quad(self.gl)
    }

    pub(super) fn establish_scene_state_for_framebuffer(
        &self,
        framebuffer: Option<glow::Framebuffer>,
    ) {
        super::super::super::scene_state::establish_scene_gl_state(
            self.gl,
            self.scene.current_size,
            self.scene.program,
            framebuffer,
        );
    }

    pub(super) fn establish_ordinary_scene_state(&self) {
        self.establish_scene_state_for_framebuffer(self.scene.active_output_framebuffer);
    }

    pub(super) fn establish_effect_composition_state(&self, target: EffectFramebufferTarget) {
        self.establish_scene_state_for_framebuffer(target.framebuffer);
    }

    pub(super) fn bind_active_output_framebuffer(&self) {
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, self.scene.active_output_framebuffer);
        }
    }

    pub(super) fn presentation_opacity_for_visual_group(
        &self,
        visual_group: Option<VisualGroupId>,
    ) -> f32 {
        self.scene
            .presentation_opacity_for_visual_group(visual_group)
    }

    pub(super) fn presentation_clip_for_visual_group(
        &self,
        visual_group: Option<VisualGroupId>,
    ) -> Option<EglRect> {
        self.scene.presentation_clip_for_visual_group(visual_group)
    }

    pub(super) fn presentation_owner_for_visual_group(
        &self,
        visual_group: Option<VisualGroupId>,
    ) -> Option<u32> {
        self.scene.presentation_owner_for_visual_group(visual_group)
    }

    pub(in crate::egl_renderer) fn begin_precomputed_build_scope(
        &mut self,
    ) -> Option<GraphTimingScope> {
        self.runtime
            .effect_gpu_profiler
            .begin_precomputed_build(self.gl, self.runtime.effect_trace.frame_id())
    }

    pub(in crate::egl_renderer) fn begin_precomputed_build_stage(
        &mut self,
        scope: GraphTimingScope,
        stage_index: usize,
        kind: RenderPassKind,
        work: PassTimingWork,
        capture: Option<CaptureTimingMetadata>,
    ) -> Option<PassTimingSpan> {
        self.runtime.effect_gpu_profiler.begin_precomputed_stage(
            self.gl,
            scope,
            stage_index,
            kind,
            work,
            capture,
        )
    }

    pub(in crate::egl_renderer) fn end_precomputed_build_stage(
        &mut self,
        span: Option<PassTimingSpan>,
    ) {
        self.runtime
            .effect_gpu_profiler
            .end_pass(self.gl, span, None, 0);
    }

    pub(in crate::egl_renderer) fn end_precomputed_build_scope(
        &mut self,
        scope: Option<GraphTimingScope>,
    ) -> bool {
        self.runtime.effect_gpu_profiler.end_graph(self.gl, scope)
    }

    pub(in crate::egl_renderer) fn replay_precomputed_backdrop_capture(
        &mut self,
        capture_texture: &PooledEffectTexture,
        anchor: oblivion_one::compositor::EffectAnchor,
        visual_group: Option<VisualGroupId>,
        anchor_scope: oblivion_one::compositor::EffectAnchorScope,
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> RendererResult<Option<GraphTimingScope>> {
        let output_size = self.scene.current_size;
        let capture_pixels = u64::from(output_size.0).saturating_mul(u64::from(output_size.1));
        let capture_work = PassTimingWork {
            cost: None,
            cost_prediction_ns: None,
            effect_pixels: capture_pixels,
            damage_rect_count: 1,
            damage_bbox_pixels: capture_pixels,
            target_width: output_size.0,
            target_height: output_size.1,
        };
        let indices = super::super::capture::indices_for_capture(
            &self.scene.capture_layers,
            &self.scene.capture_visual_groups,
            anchor,
            false,
            visual_group,
            anchor_scope,
        );
        let full_output = [OutputRect::new(0, 0, output_size.0, output_size.1)];
        let output_domain = EffectRect::new(0, 0, output_size.0, output_size.1)
            .ok_or_else(|| io::Error::other("invalid precomputed backdrop output size"))?;
        let timing_scope = self.begin_precomputed_build_scope();
        let capture_span = timing_scope.and_then(|scope| {
            self.begin_precomputed_build_stage(
                scope,
                0,
                RenderPassKind::SceneCapture,
                capture_work,
                Some(CaptureTimingMetadata {
                    mode: super::super::gpu_timing::CaptureTimingMode::Replay,
                    checkpoint_count: 0,
                }),
            )
        });
        let gl = self.gl;
        let _canonical_dither_restore = canonical_offscreen_dither_restore(
            gl,
            self.runtime.canonical_blur_semantics_policy,
            true,
        );
        // Scene vertices are built for the output framebuffer's origin, so a
        // plain scene replay stores the backdrop in scanout orientation (upside
        // down on native top-left scanout). The capture program reprojects
        // into the bottom-left graph texture, exactly like exact Replay
        // captures.
        let capture_result: RendererResult<()> = (|| {
            self.runtime
                .effect_resources
                .bind_draw_target(self.gl, capture_texture)?;
            unsafe {
                self.gl
                    .viewport(0, 0, output_size.0 as i32, output_size.1 as i32);
                self.gl.disable(glow::SCISSOR_TEST);
                self.gl.disable(glow::BLEND);
                self.gl.clear_color(0.0, 0.0, 0.0, 1.0);
                self.gl.clear(glow::COLOR_BUFFER_BIT);
            }
            establish_effect_pass_blend_state(self.gl, capture_blend_mode());
            unsafe {
                self.gl.use_program(Some(self.runtime.capture_program));
                if let Some(location) = self.capture_uniform_location("u_capture_output_size") {
                    let size = self.output_target_space.output_size();
                    self.gl.uniform_2_f32(
                        Some(&location),
                        size.0.max(1) as f32,
                        size.1.max(1) as f32,
                    );
                }
                if let Some(location) = self.capture_uniform_location("u_capture_domain") {
                    self.gl.uniform_4_f32(
                        Some(&location),
                        0.0,
                        0.0,
                        output_size.0.max(1) as f32,
                        output_size.1.max(1) as f32,
                    );
                }
                if let Some(location) =
                    self.capture_uniform_location("u_capture_origin_bottom_left")
                {
                    self.gl.uniform_1_i32(
                        Some(&location),
                        i32::from(matches!(
                            framebuffer_origin,
                            OutputFramebufferOrigin::BottomLeft
                        )),
                    );
                }
            }
            self.scene.capture_unattenuated_visual_group = visual_group;
            self.scene.capture_unclipped_presentation_owner =
                self.presentation_owner_for_visual_group(visual_group);
            let draw_result = self.draw_capture_commands_for_regions(
                &indices,
                &full_output,
                output_domain,
                output_size,
                framebuffer_origin,
                false,
            );
            self.scene.capture_unattenuated_visual_group = None;
            self.scene.capture_unclipped_presentation_owner = None;
            draw_result.map(|_| ())
        })();
        // Restore both read/draw bindings even on capture failure, without
        // transiently binding the default framebuffer or toggling blend twice.
        self.establish_scene_state_for_framebuffer(self.scene.active_output_framebuffer);
        self.end_precomputed_build_stage(capture_span);
        match capture_result {
            Ok(()) => Ok(timing_scope),
            Err(error) => {
                self.end_precomputed_build_scope(timing_scope);
                Err(error)
            }
        }
    }
}

impl EffectExecutionContext<'_> {
    /// Execute an ordinary or effect scene plan command-first. Plans contain
    /// only command and repair indices; commands and textures remain owned by
    /// their existing renderer state.
    pub(in crate::egl_renderer) fn draw_scene_region_plan(&mut self) -> RendererResult<()> {
        self.draw_command_region_plan(
            false,
            RegionPlanScissorMode::Framebuffer(self.output_target_space.framebuffer_origin()),
            None,
        )
    }

    fn draw_effect_region_plan(
        &mut self,
        framebuffer_origin: OutputFramebufferOrigin,
        command_timing: Option<&mut CheckpointReplayCommandTimingContext>,
    ) -> RendererResult<()> {
        self.draw_command_region_plan(
            true,
            RegionPlanScissorMode::Framebuffer(framebuffer_origin),
            command_timing,
        )
    }

    fn draw_capture_region_plan(
        &mut self,
        framebuffer_origin: OutputFramebufferOrigin,
        target_domain: EffectRect,
        target_size: (u32, u32),
    ) -> RendererResult<()> {
        self.draw_command_region_plan(
            true,
            RegionPlanScissorMode::CaptureTarget {
                framebuffer_origin,
                target_domain,
                target_size,
            },
            None,
        )
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn draw_adjusted_wallpaper(
        &mut self,
        command: &SceneDrawSnapshot,
        opacity: f32,
        target_space: crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace,
    ) -> RendererResult<bool> {
        let Some(active) = self
            .scene
            .wallpaper_color
            .filter(|active| active.layer == command.layer)
        else {
            return Ok(false);
        };
        let capture = self.capture_program_bound();
        let original = if capture {
            self.runtime.capture_program
        } else {
            self.scene.program
        };
        self.scene.wallpaper_color_programs.draw(
            self.gl,
            active,
            original,
            capture,
            target_space,
            opacity,
            command.vertex_start as i32,
            command.vertex_count as i32,
        )?;
        Ok(true)
    }

    #[cfg(feature = "vulkan-yuv")]
    fn external_yuv_draw(
        &self,
        layer: EglDrawLayer,
    ) -> Option<crate::egl_renderer::resources::yuv_external::ExternalDraw> {
        let EglDrawLayer::Surface(id) = layer else {
            return None;
        };
        self.sources.ordinary.external_yuv_for_surface(id)
    }

    #[cfg(feature = "vulkan-yuv")]
    fn bind_external_yuv(
        &self,
        draw: &crate::egl_renderer::resources::yuv_external::ExternalDraw,
        command: &SceneDrawSnapshot,
        opacity: f32,
        capture: bool,
        target: crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace,
    ) {
        use crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace;
        let program = if capture { draw.capture } else { draw.scene };
        unsafe {
            self.gl.use_program(Some(program.program));
            self.gl.bind_texture(
                crate::egl_renderer::resources::yuv_external::EXTERNAL_TARGET,
                Some(draw.texture),
            );
            self.gl.uniform_1_i32(program.sampler.as_ref(), 0);
            self.gl
                .uniform_1_f32(program.opacity.as_ref(), opacity * command.surface_alpha);
            if capture {
                let size = target.output_size();
                let domain = match target {
                    LifecycleRenderTargetSpace::Capture { capture_domain, .. } => capture_domain,
                    LifecycleRenderTargetSpace::Output { .. } => {
                        OutputRect::new(0, 0, size.0, size.1)
                    }
                };
                self.gl.uniform_2_f32(
                    program.capture[0].as_ref(),
                    size.0.max(1) as f32,
                    size.1.max(1) as f32,
                );
                self.gl.uniform_4_f32(
                    program.capture[1].as_ref(),
                    domain.x as f32,
                    domain.y as f32,
                    domain.width.max(1) as f32,
                    domain.height.max(1) as f32,
                );
                self.gl.uniform_1_i32(
                    program.capture[2].as_ref(),
                    i32::from(matches!(
                        target.framebuffer_origin(),
                        OutputFramebufferOrigin::BottomLeft
                    )),
                );
            }
        }
        self.set_corner_mask_uniforms(&program.corner, command.corner_mask);
        self.set_shadow_uniforms(&program.shadow, command.shadow_mask);
    }

    #[cfg(feature = "vulkan-yuv")]
    fn unbind_external_yuv(&self, capture: bool) {
        unsafe {
            self.gl.bind_texture(
                crate::egl_renderer::resources::yuv_external::EXTERNAL_TARGET,
                None,
            );
            self.gl.use_program(Some(if capture {
                self.runtime.capture_program
            } else {
                self.scene.program
            }));
        }
    }

    fn draw_command_region_plan(
        &mut self,
        effect_plan: bool,
        scissor_mode: RegionPlanScissorMode,
        mut command_timing: Option<&mut CheckpointReplayCommandTimingContext>,
    ) -> RendererResult<()> {
        let capture_plan = matches!(scissor_mode, RegionPlanScissorMode::CaptureTarget { .. });
        let target_space = match scissor_mode {
            RegionPlanScissorMode::Framebuffer(origin) => {
                crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::output(
                    self.output_target_space.output_size(),
                    origin,
                )
            }
            RegionPlanScissorMode::CaptureTarget {
                framebuffer_origin,
                target_domain,
                target_size,
            } => crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::capture(
                self.output_target_space.output_size(),
                OutputRect::new(
                    target_domain.x,
                    target_domain.y,
                    target_domain.width,
                    target_domain.height,
                ),
                target_size,
                framebuffer_origin,
            ),
        };
        let plan_is_executable = if effect_plan {
            self.scene
                .effect_region_plan
                .is_executable_for(&self.scene.commands)
        } else {
            self.scene
                .scene_region_plan
                .is_executable_for(&self.scene.commands)
        };
        if !plan_is_executable {
            return Err(std::io::Error::other("scene region plan is stale").into());
        }
        let planned_command_count = if effect_plan {
            self.scene.effect_region_plan.commands.len()
        } else {
            self.scene.scene_region_plan.commands.len()
        };
        let capture = self.capture_program_bound();
        let opacity_location = if capture {
            self.capture_uniform_location("u_opacity")
        } else {
            self.scene.presentation_opacity_location
        };
        let corner_locations = self.corner_uniform_locations(capture);
        let shadow_locations = self.shadow_uniform_locations(capture);
        let mut batch_state = SceneBatchGlState::default();
        let mut pending = PendingSceneDraw::default();
        let mut last_scissor = None;
        let mut sampler = SceneSamplerBinding::new(self.gl, self.scene.scene_samplers);
        let mut shader = SceneShaderBinding::new(
            self.gl,
            self.scene.program,
            if capture {
                None
            } else {
                self.scene.plain_program.clone()
            },
        );

        let (outer_commands_visited, command_repair_tests, planned_commands, clip_pieces) =
            if effect_plan {
                let stats = &self.scene.effect_region_plan.stats;
                (
                    stats.outer_commands_visited,
                    stats.command_repair_tests,
                    stats.planned_commands,
                    stats.clip_pieces,
                )
            } else {
                let stats = &self.scene.scene_region_plan.stats;
                (
                    stats.outer_commands_visited,
                    stats.command_repair_tests,
                    stats.planned_commands,
                    stats.clip_pieces,
                )
            };
        if capture_plan {
            self.scene
                .frame_stats
                .replay_capture_actual_scene_commands_visited = self
                .scene
                .frame_stats
                .replay_capture_actual_scene_commands_visited
                .saturating_add(outer_commands_visited);
            self.scene
                .frame_stats
                .replay_capture_actual_command_region_tests = self
                .scene
                .frame_stats
                .replay_capture_actual_command_region_tests
                .saturating_add(command_repair_tests);
            self.scene
                .frame_stats
                .replay_capture_actual_planned_commands = self
                .scene
                .frame_stats
                .replay_capture_actual_planned_commands
                .saturating_add(planned_commands);
            self.scene.frame_stats.replay_capture_actual_clip_pieces = self
                .scene
                .frame_stats
                .replay_capture_actual_clip_pieces
                .saturating_add(clip_pieces);
        } else if effect_plan {
            self.scene.frame_stats.effect_scene_replay_commands_visited = self
                .scene
                .frame_stats
                .effect_scene_replay_commands_visited
                .saturating_add(outer_commands_visited);
            self.scene
                .frame_stats
                .effect_scene_replay_command_region_tests = self
                .scene
                .frame_stats
                .effect_scene_replay_command_region_tests
                .saturating_add(command_repair_tests);
            self.scene.frame_stats.effect_scene_replay_planned_commands = self
                .scene
                .frame_stats
                .effect_scene_replay_planned_commands
                .saturating_add(planned_commands);
            self.scene.frame_stats.effect_scene_replay_clip_pieces = self
                .scene
                .frame_stats
                .effect_scene_replay_clip_pieces
                .saturating_add(clip_pieces);
        }
        if self.scene.vertices.is_empty() || planned_command_count == 0 {
            if !effect_plan {
                self.scene.frame_stats.base_region_texture_binds = 0;
                self.scene.frame_stats.base_region_draw_calls = 0;
            }
            return Ok(());
        }
        if capture_plan {
            self.scene
                .frame_stats
                .replay_capture_actual_scene_commands_visited = self
                .scene
                .frame_stats
                .replay_capture_actual_scene_commands_visited
                .saturating_add(planned_command_count);
        } else if effect_plan {
            self.scene.frame_stats.effect_scene_replay_commands_visited = self
                .scene
                .frame_stats
                .effect_scene_replay_commands_visited
                .saturating_add(planned_command_count);
        }
        let required_size = self.scene.vertices.len() * std::mem::size_of::<EglTexturedVertex>();
        let mut uploaded = false;
        if self.scene.scene_geometry_dirty {
            self.scene.scene_vertex_stream.upload(
                self.gl,
                self.scene.scene_vertex_array,
                self.scene.scene_vertex_buffer,
                &mut self.scene.scene_vertex_buffer_capacity,
                bytemuck::cast_slice(self.scene.vertices.as_slice()),
            );
            self.scene.scene_geometry_dirty = false;
            uploaded = true;
        }
        unsafe {
            self.gl
                .bind_vertex_array(Some(self.scene.scene_vertex_array));
        }

        let mut commands_considered = 0usize;
        let mut commands_executed = 0usize;
        let mut commands_rejected_outside_damage = 0usize;
        let mut missing_required_decoration_resources = 0usize;
        let mut texture_binds = 0usize;
        let mut draw_calls = 0usize;
        let mut special_debug =
            (!capture_plan && special_workspace_render_debug_enabled()).then(Vec::new);
        for planned_index in 0..planned_command_count {
            let planned = if effect_plan {
                self.scene.effect_region_plan.commands[planned_index]
            } else {
                self.scene.scene_region_plan.commands[planned_index]
            };
            let command = &self.scene.commands[planned.command_index];
            commands_considered += 1;
            if let Some(log) = special_debug.as_mut() {
                let texture = if self.texture_for_layer(command.layer).is_some() {
                    ""
                } else {
                    "!no_texture"
                };
                let opacity = self
                    .scene
                    .presentation_opacities
                    .get(planned.command_index)
                    .copied()
                    .unwrap_or(1.0);
                log.push(format!(
                    "{}{texture}@{opacity:.3}",
                    special_debug_layer_name(command.layer)
                ));
            }
            let bypass_presentation_clip = self
                .scene
                .capture_unclipped_presentation_owner
                .is_some_and(|owner| {
                    command
                        .visual_group
                        .and_then(|group| self.scene.presentation_visual_group_owners.get(&group))
                        .is_some_and(|command_owner| *command_owner == owner)
                });
            let presentation_clip = if bypass_presentation_clip {
                None
            } else {
                command.presentation_clip
            };
            let output_clip = match presentation_clip {
                Some(clip) => match output_rect_for_egl_clip(clip) {
                    Some(clip) => Some(clip),
                    None => continue,
                },
                None => None,
            };
            let has_active_clip = (0..planned.clips_len).any(|clip_offset| {
                let clip_index = planned.clips_start + clip_offset;
                let repair = if effect_plan {
                    let repair_index =
                        self.scene.effect_region_plan.clip_repair_indices[clip_index];
                    self.scene.effect_region_plan.repairs[repair_index]
                } else {
                    let repair_index = self.scene.scene_region_plan.clip_repair_indices[clip_index];
                    self.scene.scene_region_plan.repairs[repair_index]
                };
                output_clip
                    .map_or(Some(repair), |clip| intersect_output_rect(repair, clip))
                    .is_some_and(|clip| command.bounds.intersects_output_rect(clip))
            });
            if !has_active_clip {
                commands_rejected_outside_damage += planned.clips_len;
                continue;
            }
            // Snapshot only after clipping/visibility rejection, before mutable
            // execution can temporarily replace the scene's command storage.
            let command = SceneDrawSnapshot::from(command);
            if let EglDrawLayer::LifecycleOverlay(identity) = command.layer {
                draw_calls += pending.flush(self.gl);
                sampler.select(0, false);
                if shader.select(false) {
                    batch_state.invalidate();
                }
                batch_state.set_blend(self.gl, true);
                last_scissor = None;
                let command_span = if self.lifecycle_dispatch.is_some() {
                    command_timing.as_deref_mut().and_then(|context| {
                        self.begin_checkpoint_command_timing(
                            context,
                            &command,
                            planned.command_index,
                            planned.clips_len,
                        )
                    })
                } else {
                    None
                };
                let mut lifecycle_draw_calls = 0usize;
                let mut dispatch_error = None;
                for clip_offset in 0..planned.clips_len {
                    let clip_index = planned.clips_start + clip_offset;
                    let repair = if effect_plan {
                        let repair_index =
                            self.scene.effect_region_plan.clip_repair_indices[clip_index];
                        self.scene.effect_region_plan.repairs[repair_index]
                    } else {
                        let repair_index =
                            self.scene.scene_region_plan.clip_repair_indices[clip_index];
                        self.scene.scene_region_plan.repairs[repair_index]
                    };
                    let effective_scissor = match output_clip {
                        Some(clip) => intersect_output_rect(repair, clip),
                        None => Some(repair),
                    };
                    let Some(effective_scissor) = effective_scissor else {
                        continue;
                    };
                    self.set_scissor_for_target_space(Some(effective_scissor), target_space);
                    if command.bounds.intersects_output_rect(effective_scissor) {
                        match self.dispatch_lifecycle_overlay(
                            identity,
                            Some(effective_scissor),
                            target_space,
                            command_span.is_some(),
                        ) {
                            Ok(draw_calls) => {
                                lifecycle_draw_calls =
                                    lifecycle_draw_calls.saturating_add(draw_calls);
                            }
                            Err(error) => {
                                dispatch_error = Some(error);
                                break;
                            }
                        }
                    }
                }
                if let Some(command_span) = command_span {
                    self.end_checkpoint_command_timing(command_span, lifecycle_draw_calls);
                }
                if let Some(error) = dispatch_error {
                    return Err(error);
                }
                batch_state.invalidate();
                continue;
            }
            let texture = self.texture_for_layer(command.layer);
            #[cfg(feature = "vulkan-yuv")]
            let external = self.external_yuv_draw(command.layer);
            #[cfg(feature = "vulkan-yuv")]
            let direct_yuv = external.is_some();
            #[cfg(not(feature = "vulkan-yuv"))]
            let direct_yuv = false;
            #[cfg(feature = "vulkan-yuv")]
            let texture = external.as_ref().map(|draw| draw.texture).or(texture);
            let Some(texture) = texture else {
                if Self::is_required_decoration_layer(command.layer) {
                    missing_required_decoration_resources += 1;
                }
                continue;
            };

            let command_span = command_timing.as_deref_mut().and_then(|context| {
                self.begin_checkpoint_command_timing(
                    context,
                    &command,
                    planned.command_index,
                    planned.clips_len,
                )
            });
            let mut command_draw_calls = 0usize;

            let opacity = if self.scene.capture_unattenuated_visual_group.is_some()
                && self.scene.capture_unattenuated_visual_group == command.visual_group
            {
                1.0
            } else {
                self.scene
                    .presentation_opacities
                    .get(planned.command_index)
                    .copied()
                    .unwrap_or(1.0)
            } * command.surface_alpha;
            #[cfg(feature = "wallpaper-runtime")]
            let adjusted_layer = self
                .scene
                .wallpaper_color
                .is_some_and(|active| active.layer == command.layer);
            #[cfg(not(feature = "wallpaper-runtime"))]
            let adjusted_layer = false;
            let blend = direct_yuv
                || adjusted_layer
                || !command.opaque
                || opacity != 1.0
                || opacity_location.is_none()
                || command.corner_mask.is_some()
                || command.shadow_mask.is_some();
            let filter = match command.sampling {
                SurfaceSampling::ExactNearest => glow::NEAREST,
                SurfaceSampling::ScaledLinear => glow::LINEAR,
            } as i32;
            let single_clip = if command_timing.is_none()
                && planned.clips_len == 1
                && !direct_yuv
                && !adjusted_layer
            {
                let repair = if effect_plan {
                    let index =
                        self.scene.effect_region_plan.clip_repair_indices[planned.clips_start];
                    self.scene.effect_region_plan.repairs[index]
                } else {
                    let index =
                        self.scene.scene_region_plan.clip_repair_indices[planned.clips_start];
                    self.scene.scene_region_plan.repairs[index]
                };
                match output_clip {
                    Some(clip) => intersect_output_rect(repair, clip),
                    None => Some(repair),
                }
                .filter(|clip| command.bounds.intersects_output_rect(*clip))
            } else {
                None
            };
            let plain = shader.plain.is_some()
                && !direct_yuv
                && !adjusted_layer
                && command.corner_mask.is_none()
                && command.shadow_mask.is_none();
            let merge = shader.active == plain
                && single_clip.is_some()
                && last_scissor == single_clip
                && pending.contiguous(command.vertex_start)
                && batch_state.texture == Some((texture, filter, command.opaque))
                && batch_state.opacity == Some(opacity.to_bits())
                && batch_state.corner == Some(command.corner_mask.map(|mask| mask.bits()))
                && batch_state.shadow == Some(command.shadow_mask.map(|mask| mask.bits()))
                && batch_state.blend == Some(blend);
            if !merge {
                draw_calls += pending.flush(self.gl);
            }
            if shader.select(plain) {
                batch_state.invalidate();
            }
            batch_state.set_blend(self.gl, blend);
            let sampler_active = sampler.select(filter, !direct_yuv && !adjusted_layer);
            if adjusted_layer {
                batch_state.invalidate();
            }

            #[cfg(feature = "vulkan-yuv")]
            if let Some(draw) = external.as_ref() {
                let opacity = if capture
                    && self.scene.capture_unattenuated_visual_group.is_some()
                    && self.scene.capture_unattenuated_visual_group == command.visual_group
                {
                    1.0
                } else {
                    self.scene
                        .presentation_opacities
                        .get(planned.command_index)
                        .copied()
                        .unwrap_or(1.0)
                };
                self.bind_external_yuv(draw, &command, opacity, capture, target_space);
                batch_state.invalidate();
                texture_binds += 1;
            }
            if !direct_yuv {
                unsafe {
                    let opaque = command.opaque;
                    let (bind, filter_changed, alpha_changed) =
                        batch_state.texture_changes(texture, filter, opaque);
                    if bind {
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                        texture_binds += 1;
                    }
                    if filter_changed && !sampler_active {
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MIN_FILTER,
                            filter,
                        );
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MAG_FILTER,
                            filter,
                        );
                    }
                    if alpha_changed {
                        crate::egl_renderer::geometry::set_bound_texture_opaque_alpha(
                            self.gl, opaque,
                        );
                    }
                    let draw_opacity_location = if shader.active {
                        shader.plain.as_ref().map(|(_, location)| location)
                    } else {
                        opacity_location.as_ref()
                    };
                    if let Some(location) = draw_opacity_location {
                        let presentation_opacity = opacity;
                        if SceneBatchGlState::changed(
                            &mut batch_state.opacity,
                            presentation_opacity.to_bits(),
                        ) {
                            self.gl.uniform_1_f32(Some(location), presentation_opacity);
                        }
                    }
                    if SceneBatchGlState::changed(
                        &mut batch_state.corner,
                        command.corner_mask.map(|mask| mask.bits()),
                    ) && !shader.active
                    {
                        self.set_corner_mask_uniforms(&corner_locations, command.corner_mask);
                    }
                    if SceneBatchGlState::changed(
                        &mut batch_state.shadow,
                        command.shadow_mask.map(|mask| mask.bits()),
                    ) && !shader.active
                    {
                        self.set_shadow_uniforms(&shadow_locations, command.shadow_mask);
                    }
                }
            }
            // Only the ordinary, unmasked scene can use this shader. Captures,
            // external textures and lifecycle draws retain their exact scissor path.
            if !capture
                && !direct_yuv
                && !adjusted_layer
                && command.corner_mask.is_none()
                && command.shadow_mask.is_none()
                && (3..=16).contains(&planned.clips_len)
                && matches!(
                    target_space,
                    crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::Output { .. }
                )
                && let Some(instanced) = self.scene.instanced_region_program.as_ref()
                && let Some(vertices) = self.scene.vertices.get(
                    command.vertex_start as usize
                        ..(command.vertex_start as usize + command.vertex_count as usize),
                )
                && let Some((uv_dx, uv_dy)) = rectangular_uv_basis(vertices)
            {
                let (width, height) = self.scene.current_size;
                let mut rects = [0.0_f32; 64];
                let mut count = 0;
                let mut valid = width > 0 && height > 0;
                for offset in 0..planned.clips_len {
                    let clip_index = planned.clips_start + offset;
                    let repair = if effect_plan {
                        self.scene.effect_region_plan.repairs
                            [self.scene.effect_region_plan.clip_repair_indices[clip_index]]
                    } else {
                        self.scene.scene_region_plan.repairs
                            [self.scene.scene_region_plan.clip_repair_indices[clip_index]]
                    };
                    let clip = match output_clip {
                        Some(clip) => intersect_output_rect(repair, clip),
                        None => Some(repair),
                    };
                    let Some(clip) =
                        clip.filter(|clip| command.bounds.intersects_output_rect(*clip))
                    else {
                        continue;
                    };
                    let x = i64::from(clip.x);
                    let y = i64::from(clip.y);
                    let right = x + i64::from(clip.width);
                    let bottom = y + i64::from(clip.height);
                    if x < 0 || y < 0 || right > i64::from(width) || bottom > i64::from(height) {
                        valid = false;
                        break;
                    }
                    let nx = |x: i64| x as f32 / width as f32 * 2.0 - 1.0;
                    let ny = |y: i64| y as f32 / height as f32 * 2.0 - 1.0;
                    let (low, high) = match target_space.framebuffer_origin() {
                        OutputFramebufferOrigin::BottomLeft => (-ny(bottom), -ny(y)),
                        OutputFramebufferOrigin::TopLeftScanout => (ny(y), ny(bottom)),
                    };
                    rects[count * 4..count * 4 + 4].copy_from_slice(&[nx(x), low, nx(right), high]);
                    count += 1;
                }
                if valid && count >= 3 {
                    // No pending draw can exist: a multi-clip command flushes it above.
                    unsafe {
                        self.gl.disable(glow::SCISSOR_TEST);
                        self.gl.use_program(Some(instanced.program));
                        self.gl
                            .uniform_4_f32_slice(Some(&instanced.rects), &rects[..count * 4]);
                        self.gl
                            .uniform_2_f32(Some(&instanced.uv_dx), uv_dx[0], uv_dx[1]);
                        self.gl
                            .uniform_2_f32(Some(&instanced.uv_dy), uv_dy[0], uv_dy[1]);
                        self.gl.uniform_1_f32(Some(&instanced.opacity), opacity);
                        self.gl.draw_arrays_instanced(
                            glow::TRIANGLES,
                            command.vertex_start as i32,
                            command.vertex_count as i32,
                            count as i32,
                        );
                        let resume = if shader.active {
                            shader.plain.as_ref().unwrap().0
                        } else {
                            self.scene.program
                        };
                        self.gl.use_program(Some(resume));
                    }
                    last_scissor = None;
                    commands_executed += count;
                    commands_rejected_outside_damage += planned.clips_len - count;
                    draw_calls += 1;
                    if let Some(command_span) = command_span {
                        self.end_checkpoint_command_timing(command_span, 1);
                    }
                    continue;
                }
            }
            for clip_offset in 0..planned.clips_len {
                let clip_index = planned.clips_start + clip_offset;
                let repair = if effect_plan {
                    let repair_index =
                        self.scene.effect_region_plan.clip_repair_indices[clip_index];
                    self.scene.effect_region_plan.repairs[repair_index]
                } else {
                    let repair_index = self.scene.scene_region_plan.clip_repair_indices[clip_index];
                    self.scene.scene_region_plan.repairs[repair_index]
                };
                let effective_scissor = match output_clip {
                    Some(clip) => intersect_output_rect(repair, clip),
                    None => Some(repair),
                };
                let Some(effective_scissor) = effective_scissor else {
                    continue;
                };
                if last_scissor != Some(effective_scissor) {
                    draw_calls += pending.flush(self.gl);
                    self.set_scissor_for_target_space(Some(effective_scissor), target_space);
                    last_scissor = Some(effective_scissor);
                }
                if !command.bounds.intersects_output_rect(effective_scissor) {
                    commands_rejected_outside_damage += 1;
                    continue;
                }
                #[cfg(feature = "wallpaper-runtime")]
                let adjusted = !direct_yuv
                    && self.scene.wallpaper_color.is_some()
                    && self.draw_adjusted_wallpaper(
                        &command,
                        if self.scene.capture_unattenuated_visual_group.is_some()
                            && self.scene.capture_unattenuated_visual_group == command.visual_group
                        {
                            command.surface_alpha
                        } else {
                            self.scene
                                .presentation_opacities
                                .get(planned.command_index)
                                .copied()
                                .unwrap_or(1.0)
                                * command.surface_alpha
                        },
                        target_space,
                    )?;
                #[cfg(not(feature = "wallpaper-runtime"))]
                let adjusted = false;
                if adjusted {
                    batch_state.invalidate();
                    last_scissor = None;
                    draw_calls += 1;
                    command_draw_calls = command_draw_calls.saturating_add(1);
                } else if single_clip.is_some() {
                    pending.append(command.vertex_start, command.vertex_count);
                } else {
                    unsafe {
                        self.gl.draw_arrays(
                            glow::TRIANGLES,
                            command.vertex_start as i32,
                            command.vertex_count as i32,
                        );
                    }
                    draw_calls += 1;
                    command_draw_calls = command_draw_calls.saturating_add(1);
                }
                commands_executed += 1;
            }
            #[cfg(feature = "vulkan-yuv")]
            if direct_yuv {
                self.unbind_external_yuv(capture);
                batch_state.invalidate();
            }
            if let Some(command_span) = command_span {
                self.end_checkpoint_command_timing(command_span, command_draw_calls);
            }
        }
        draw_calls += pending.flush(self.gl);
        sampler.select(0, false);
        if shader.select(false) {
            batch_state.invalidate();
        }
        batch_state.set_blend(self.gl, true);
        if batch_state.corner != Some(None) {
            self.set_corner_mask_uniforms(&corner_locations, None);
        }
        if batch_state.shadow != Some(None) {
            self.set_shadow_uniforms(&shadow_locations, None);
        }
        self.set_scissor_for_target_space(None, target_space);
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, None);
        }
        if let Some(log) = special_debug {
            let (repairs, planned) = if effect_plan {
                (
                    &self.scene.effect_region_plan.repairs,
                    &self.scene.effect_region_plan.commands,
                )
            } else {
                (
                    &self.scene.scene_region_plan.repairs,
                    &self.scene.scene_region_plan.commands,
                )
            };
            let culled = self
                .scene
                .commands
                .iter()
                .enumerate()
                .filter(|(index, _)| !planned.iter().any(|p| p.command_index == *index))
                .map(|(_, command)| special_debug_layer_name(command.layer))
                .collect::<Vec<_>>();
            let repairs = repairs
                .iter()
                .map(|r| format!("{},{} {}x{}", r.x, r.y, r.width, r.height))
                .collect::<Vec<_>>();
            eprintln!(
                "typhon.special_render plan={} repairs=[{}] drawn=[{}] not_planned=[{}]",
                if effect_plan { "effect" } else { "scene" },
                repairs.join(" "),
                log.join(" "),
                culled.join(" ")
            );
        }

        self.scene.frame_stats.commands_considered = self
            .scene
            .frame_stats
            .commands_considered
            .saturating_add(commands_considered);
        self.scene.frame_stats.commands_executed = self
            .scene
            .frame_stats
            .commands_executed
            .saturating_add(commands_executed);
        self.scene.frame_stats.commands_rejected_outside_damage = self
            .scene
            .frame_stats
            .commands_rejected_outside_damage
            .saturating_add(commands_rejected_outside_damage);
        self.scene.frame_stats.missing_required_decoration_resources = self
            .scene
            .frame_stats
            .missing_required_decoration_resources
            .saturating_add(missing_required_decoration_resources);
        self.scene.frame_stats.texture_binds = self
            .scene
            .frame_stats
            .texture_binds
            .saturating_add(texture_binds);
        if capture_plan {
            self.scene.frame_stats.replay_capture_actual_texture_binds = self
                .scene
                .frame_stats
                .replay_capture_actual_texture_binds
                .saturating_add(texture_binds);
            self.scene.frame_stats.replay_capture_actual_draw_calls = self
                .scene
                .frame_stats
                .replay_capture_actual_draw_calls
                .saturating_add(draw_calls);
        } else if effect_plan {
            self.scene.frame_stats.effect_scene_replay_texture_binds = self
                .scene
                .frame_stats
                .effect_scene_replay_texture_binds
                .saturating_add(texture_binds);
            self.scene.frame_stats.effect_scene_replay_draw_calls = self
                .scene
                .frame_stats
                .effect_scene_replay_draw_calls
                .saturating_add(draw_calls);
        } else {
            self.scene.frame_stats.base_region_texture_binds = texture_binds;
            self.scene.frame_stats.base_region_draw_calls = draw_calls;
        }
        self.scene.frame_stats.draw_calls =
            self.scene.frame_stats.draw_calls.saturating_add(draw_calls);
        self.scene.frame_stats.draw_command_replays = self
            .scene
            .frame_stats
            .draw_command_replays
            .saturating_add(commands_executed);
        if uploaded {
            self.scene.frame_stats.scene_vbo_uploads =
                self.scene.frame_stats.scene_vbo_uploads.saturating_add(1);
            self.scene.frame_stats.scene_vbo_upload_bytes = self
                .scene
                .frame_stats
                .scene_vbo_upload_bytes
                .saturating_add(required_size);
        }
        Ok(())
    }

    fn set_scene_scissor_with_origin(
        &self,
        scissor: Option<OutputRect>,
        framebuffer_origin: OutputFramebufferOrigin,
    ) {
        unsafe {
            if let Some(rect) = scissor {
                let y = match framebuffer_origin {
                    OutputFramebufferOrigin::BottomLeft => self
                        .scene
                        .current_size
                        .1
                        .saturating_sub(rect.y.max(0) as u32 + rect.height)
                        as i32,
                    OutputFramebufferOrigin::TopLeftScanout => rect.y,
                };
                self.gl.enable(glow::SCISSOR_TEST);
                self.gl
                    .scissor(rect.x, y, rect.width as i32, rect.height as i32);
            } else {
                self.gl.disable(glow::SCISSOR_TEST);
            }
        }
    }

    fn set_scissor_for_target_space(
        &self,
        output_scissor: Option<OutputRect>,
        target_space: crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace,
    ) -> bool {
        match (output_scissor, target_space) {
            (
                Some(output_scissor),
                crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::Output {
                    framebuffer_origin,
                    ..
                },
            ) => {
                self.set_scene_scissor_with_origin(Some(output_scissor), framebuffer_origin);
                true
            }
            (
                Some(output_scissor),
                crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::Capture {
                    capture_domain,
                    target_size,
                    ..
                },
            ) => self.set_capture_target_scissor(output_scissor, capture_domain, target_size),
            (None, target_space) => {
                self.set_scene_scissor_with_origin(None, target_space.framebuffer_origin());
                false
            }
        }
    }

    fn set_capture_target_scissor(
        &self,
        output_rect: OutputRect,
        capture_domain: OutputRect,
        target_size: (u32, u32),
    ) -> bool {
        let Some(scissor) =
            capture_target_gl_scissor_for_output_clip(output_rect, capture_domain, target_size)
        else {
            unsafe {
                self.gl.enable(glow::SCISSOR_TEST);
                self.gl.scissor(0, 0, 0, 0);
            }
            return false;
        };
        unsafe {
            self.gl.enable(glow::SCISSOR_TEST);
            self.gl
                .scissor(scissor.x, scissor.y, scissor.width, scissor.height);
        }
        true
    }

    pub(super) fn begin_effect_repaint(
        &mut self,
        plan: &RepaintPlan,
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> RendererResult<Vec<OutputRect>> {
        self.scene
            .begin_effect_repaint(self.gl, plan, framebuffer_origin)
    }

    pub(super) fn clear_effect_scene_work(
        &mut self,
        rects: &[OutputRect],
        framebuffer_origin: OutputFramebufferOrigin,
        composition_draw: EffectFramebufferTarget,
    ) -> RendererResult<()> {
        self.scene
            .clear_effect_scene_work(self.gl, rects, framebuffer_origin, composition_draw)
    }

    pub(in crate::egl_renderer) fn draw_effect_scene_range(
        &mut self,
        rects: &[OutputRect],
        start: usize,
        end: usize,
        framebuffer_origin: OutputFramebufferOrigin,
        composition_draw: EffectFramebufferTarget,
    ) -> RendererResult<()> {
        self.draw_effect_scene_range_internal(
            rects,
            start,
            end,
            framebuffer_origin,
            composition_draw,
            None,
        )
    }

    pub(in crate::egl_renderer) fn draw_effect_scene_range_with_command_attribution(
        &mut self,
        rects: &[OutputRect],
        start: usize,
        end: usize,
        framebuffer_origin: OutputFramebufferOrigin,
        composition_draw: EffectFramebufferTarget,
        command_timing: &mut CheckpointReplayCommandTimingContext,
    ) -> RendererResult<()> {
        self.draw_effect_scene_range_internal(
            rects,
            start,
            end,
            framebuffer_origin,
            composition_draw,
            Some(command_timing),
        )
    }

    fn draw_effect_scene_range_internal(
        &mut self,
        rects: &[OutputRect],
        start: usize,
        end: usize,
        framebuffer_origin: OutputFramebufferOrigin,
        composition_draw: EffectFramebufferTarget,
        command_timing: Option<&mut CheckpointReplayCommandTimingContext>,
    ) -> RendererResult<()> {
        let end = end.min(self.scene.commands.len());
        let start = start.min(end);
        let force_legacy = crate::egl_renderer::geometry::scene_execution_mode()
            == crate::egl_renderer::geometry::SceneExecutionMode::Legacy;
        let (plan_fallback, plan_executable, attempted_commands_visited, attempted_region_tests) =
            if force_legacy {
                (true, false, 0, 0)
            } else {
                self.scene.effect_region_plan.build_range(
                    &self.scene.commands,
                    rects,
                    start,
                    end,
                    OcclusionPolicy::Disabled,
                );
                let plan = &self.scene.effect_region_plan;
                self.scene.frame_stats.effect_scene_replay_plan_builds = self
                    .scene
                    .frame_stats
                    .effect_scene_replay_plan_builds
                    .saturating_add(1);
                self.scene.frame_stats.effect_scene_replay_input_rects = self
                    .scene
                    .frame_stats
                    .effect_scene_replay_input_rects
                    .saturating_add(plan.stats.input_rects);
                self.scene.frame_stats.effect_scene_replay_normalized_rects = self
                    .scene
                    .frame_stats
                    .effect_scene_replay_normalized_rects
                    .saturating_add(plan.stats.normalized_rects);
                (
                    plan.fallback.is_some(),
                    plan.is_executable_for(&self.scene.commands),
                    plan.stats.outer_commands_visited,
                    plan.stats.command_repair_tests,
                )
            };
        if !plan_fallback && plan_executable {
            self.establish_effect_composition_state(composition_draw);
            return self.draw_effect_region_plan(framebuffer_origin, command_timing);
        }
        if let Some(context) = command_timing.as_deref() {
            self.runtime
                .effect_gpu_profiler
                .invalidate_checkpoint_replay_command_attribution(context.scope);
        }
        self.scene.frame_stats.effect_scene_replay_legacy_fallbacks = self
            .scene
            .frame_stats
            .effect_scene_replay_legacy_fallbacks
            .saturating_add(1);
        let texture_binds_before = self.scene.frame_stats.texture_binds;
        let draw_calls_before = self.scene.frame_stats.draw_calls;
        // Per-rect scene draws blend translucent surfaces once per rect;
        // overlapping rects would composite them twice in the overlap.
        let disjoint_rects = super::replay::coalesce_adjacent_scissors(
            super::replay::disjoint_scissor_rects(rects.to_vec()),
        );
        let target_space = crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::output(
            self.output_target_space.output_size(),
            framebuffer_origin,
        );
        for rect in &disjoint_rects {
            self.establish_effect_composition_state(composition_draw);
            self.draw_command_batch_with_visibility_and_range_in_target_space(
                true,
                Some(*rect),
                false,
                Some((start, end)),
                false,
                target_space,
            )?;
        }
        unsafe {
            self.gl.disable(glow::SCISSOR_TEST);
        }
        let command_region_tests = end
            .saturating_sub(start)
            .saturating_mul(disjoint_rects.len());
        let legacy_scan_pairs = command_region_tests;
        self.scene.frame_stats.effect_scene_replay_commands_visited = self
            .scene
            .frame_stats
            .effect_scene_replay_commands_visited
            .saturating_add(attempted_commands_visited)
            .saturating_add(legacy_scan_pairs);
        self.scene
            .frame_stats
            .effect_scene_replay_command_region_tests = self
            .scene
            .frame_stats
            .effect_scene_replay_command_region_tests
            .saturating_add(attempted_region_tests)
            .saturating_add(command_region_tests);
        self.scene.frame_stats.effect_scene_replay_texture_binds = self
            .scene
            .frame_stats
            .effect_scene_replay_texture_binds
            .saturating_add(
                self.scene
                    .frame_stats
                    .texture_binds
                    .saturating_sub(texture_binds_before),
            );
        self.scene.frame_stats.effect_scene_replay_draw_calls = self
            .scene
            .frame_stats
            .effect_scene_replay_draw_calls
            .saturating_add(
                self.scene
                    .frame_stats
                    .draw_calls
                    .saturating_sub(draw_calls_before),
            );
        Ok(())
    }

    pub(in crate::egl_renderer) fn draw_effect_overlays(
        &mut self,
        rects: &[OutputRect],
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> RendererResult<()> {
        // Overlays blend once per rect; the repaint rects may overlap (a
        // window and a menu above it), which drew translucent overlays twice
        // in the overlap: brighter, flickering menus in partial repaints.
        let disjoint_rects = super::replay::coalesce_adjacent_scissors(
            super::replay::disjoint_scissor_rects(rects.to_vec()),
        );
        let target_space = crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::output(
            self.output_target_space.output_size(),
            framebuffer_origin,
        );
        for rect in &disjoint_rects {
            self.establish_ordinary_scene_state();
            self.draw_command_batch_with_visibility_and_range_in_target_space(
                false,
                Some(*rect),
                true,
                None,
                true,
                target_space,
            )?;
        }
        unsafe {
            self.gl.disable(glow::SCISSOR_TEST);
        }
        Ok(())
    }

    pub(in crate::egl_renderer) fn draw_command_batch(
        &mut self,
        scene: bool,
        scissor: Option<OutputRect>,
    ) -> RendererResult<()> {
        self.draw_command_batch_with_visibility_and_range(scene, scissor, true, None, true)
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(in crate::egl_renderer) fn draw_command_batch_with_visibility(
        &mut self,
        scene: bool,
        scissor: Option<OutputRect>,
        plan_scene_visibility: bool,
    ) -> RendererResult<()> {
        self.draw_command_batch_with_visibility_and_range(
            scene,
            scissor,
            plan_scene_visibility,
            None,
            true,
        )
    }

    pub(in crate::egl_renderer) fn draw_command_batch_with_visibility_and_range(
        &mut self,
        scene: bool,
        scissor: Option<OutputRect>,
        plan_scene_visibility: bool,
        command_range: Option<(usize, usize)>,
        use_visibility_plan: bool,
    ) -> RendererResult<()> {
        self.draw_command_batch_with_visibility_and_range_in_target_space(
            scene,
            scissor,
            plan_scene_visibility,
            command_range,
            use_visibility_plan,
            self.output_target_space,
        )
    }

    fn draw_command_batch_with_visibility_and_range_in_target_space(
        &mut self,
        scene: bool,
        scissor: Option<OutputRect>,
        plan_scene_visibility: bool,
        command_range: Option<(usize, usize)>,
        use_visibility_plan: bool,
        target_space: crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace,
    ) -> RendererResult<()> {
        if scene && plan_scene_visibility {
            self.plan_scene_visibility(scissor);
        }
        let capture = self.capture_program_bound();
        let opacity_location = if capture {
            self.capture_uniform_location("u_opacity")
        } else {
            self.scene.presentation_opacity_location
        };
        let corner_locations = self.corner_uniform_locations(capture);
        let shadow_locations = self.shadow_uniform_locations(capture);
        let mut batch_state = SceneBatchGlState::default();
        let mut sampler = SceneSamplerBinding::new(self.gl, self.scene.scene_samplers);
        let mut shader = SceneShaderBinding::new(
            self.gl,
            self.scene.program,
            if capture {
                None
            } else {
                self.scene.plain_program.clone()
            },
        );

        let mut pending = PendingSceneDraw::default();
        let (vertices_len, commands_len) = if scene {
            (self.scene.vertices.len(), self.scene.commands.len())
        } else {
            (
                self.scene.cursor_vertices.len(),
                self.scene.cursor_commands.len(),
            )
        };
        if vertices_len == 0 || commands_len == 0 {
            return Ok(());
        }

        let initial_scissor = scissor;
        let scissor_valid = self.set_scissor_for_target_space(initial_scissor, target_space);
        if initial_scissor.is_some() && !scissor_valid {
            return Ok(());
        }
        let required_size = vertices_len * std::mem::size_of::<EglTexturedVertex>();
        let mut upload_bytes = 0;
        let mut uploaded = false;
        let vertex_array = if scene {
            if self.scene.scene_geometry_dirty {
                upload_bytes = required_size;
                self.scene.scene_vertex_stream.upload(
                    self.gl,
                    self.scene.scene_vertex_array,
                    self.scene.scene_vertex_buffer,
                    &mut self.scene.scene_vertex_buffer_capacity,
                    bytemuck::cast_slice(self.scene.vertices.as_slice()),
                );
                self.scene.scene_geometry_dirty = false;
                uploaded = true;
            }
            self.scene.scene_vertex_array
        } else {
            if self.scene.overlay_geometry_dirty {
                upload_bytes = required_size;
                self.scene.overlay_vertex_stream.upload(
                    self.gl,
                    self.scene.overlay_vertex_array,
                    self.scene.overlay_vertex_buffer,
                    &mut self.scene.overlay_vertex_buffer_capacity,
                    bytemuck::cast_slice(self.scene.cursor_vertices.as_slice()),
                );
                self.scene.overlay_geometry_dirty = false;
                uploaded = true;
            }
            self.scene.overlay_vertex_array
        };
        unsafe {
            self.gl.bind_vertex_array(Some(vertex_array));
        }

        let mut current_scissor = scissor;
        let mut commands_considered = 0;
        let mut commands_executed = 0;
        let mut commands_rejected_outside_damage = 0;
        let mut missing_required_decoration_resources: usize = 0;
        let mut texture_binds = 0;
        let mut draw_calls = 0;
        let mut special_debug = (scene && special_workspace_render_debug_enabled()).then(Vec::new);
        let (start, end) = command_range.unwrap_or((0, commands_len));
        for command_index in start.min(commands_len)..end.min(commands_len) {
            let Some(command) = (if scene {
                self.scene.commands.get(command_index)
            } else {
                self.scene.cursor_commands.get(command_index)
            }) else {
                continue;
            };
            commands_considered += 1;
            let bypass_presentation_clip = self
                .scene
                .capture_unclipped_presentation_owner
                .is_some_and(|owner| {
                    command
                        .visual_group
                        .and_then(|group| self.scene.presentation_visual_group_owners.get(&group))
                        .is_some_and(|command_owner| *command_owner == owner)
                });
            let presentation_clip = if bypass_presentation_clip {
                None
            } else {
                command.presentation_clip
            };
            let effective_scissor = if let Some(clip) = presentation_clip {
                let Some(clip) = output_rect_for_egl_clip(clip) else {
                    continue;
                };
                let Some(effective) =
                    scissor.map_or(Some(clip), |damage| intersect_output_rect(damage, clip))
                else {
                    continue;
                };
                Some(effective)
            } else {
                scissor
            };
            if current_scissor != effective_scissor {
                draw_calls += pending.flush(self.gl);
                self.set_scissor_for_target_space(effective_scissor, target_space);
                current_scissor = effective_scissor;
            }
            if effective_scissor.is_some_and(|rect| !command.bounds.intersects_output_rect(rect)) {
                commands_rejected_outside_damage += 1;
                continue;
            }
            if scene && use_visibility_plan {
                match self.scene.scene_visibility_plan[command_index] {
                    EglVisibilityDecision::Drawable => {}
                    decision @ (EglVisibilityDecision::OutsideRemaining
                    | EglVisibilityDecision::Occluded) => {
                        if let (Some(log), EglDrawLayer::Surface(surface_id)) =
                            (special_debug.as_mut(), command.layer)
                        {
                            log.push(format!(
                                "{surface_id}:{}",
                                if decision == EglVisibilityDecision::Occluded {
                                    "occluded"
                                } else {
                                    "outside"
                                }
                            ));
                        }
                        continue;
                    }
                }
            }
            // Snapshot only after clipping/visibility rejection, before mutable
            // execution can temporarily replace the scene's command storage.
            let command = SceneDrawSnapshot::from(command);
            if let EglDrawLayer::LifecycleOverlay(identity) = command.layer {
                draw_calls += pending.flush(self.gl);
                sampler.select(0, false);
                if shader.select(false) {
                    batch_state.invalidate();
                }
                batch_state.set_blend(self.gl, true);
                let _ = self.dispatch_lifecycle_overlay(
                    identity,
                    effective_scissor,
                    target_space,
                    false,
                )?;
                batch_state.invalidate();
                self.set_scissor_for_target_space(current_scissor, target_space);
                unsafe {
                    self.gl.bind_vertex_array(Some(vertex_array));
                }
                continue;
            }
            let texture = self.texture_for_layer(command.layer);
            #[cfg(feature = "vulkan-yuv")]
            let external = self.external_yuv_draw(command.layer);
            #[cfg(feature = "vulkan-yuv")]
            let direct_yuv = external.is_some();
            #[cfg(not(feature = "vulkan-yuv"))]
            let direct_yuv = false;
            #[cfg(feature = "vulkan-yuv")]
            let texture = external.as_ref().map(|draw| draw.texture).or(texture);
            let Some(texture) = texture else {
                if Self::is_required_decoration_layer(command.layer) {
                    missing_required_decoration_resources =
                        missing_required_decoration_resources.saturating_add(1);
                }
                if let Some(log) = special_debug.as_mut() {
                    log.push(format!("{:?}:no_texture", command.layer));
                }
                continue;
            };
            if let (Some(log), EglDrawLayer::Surface(surface_id)) =
                (special_debug.as_mut(), command.layer)
            {
                let opacity = self
                    .scene
                    .presentation_opacities
                    .get(command_index)
                    .copied()
                    .unwrap_or(1.0);
                log.push(format!("{surface_id}:drawn@{opacity:.3}"));
            }
            let opacity = if self.scene.capture_unattenuated_visual_group.is_some()
                && self.scene.capture_unattenuated_visual_group == command.visual_group
            {
                1.0
            } else if scene {
                self.scene
                    .presentation_opacities
                    .get(command_index)
                    .copied()
                    .unwrap_or(1.0)
            } else {
                self.scene
                    .cursor_presentation_opacities
                    .get(command_index)
                    .copied()
                    .unwrap_or(1.0)
            } * command.surface_alpha;
            #[cfg(feature = "wallpaper-runtime")]
            let adjusted_layer = scene
                && self
                    .scene
                    .wallpaper_color
                    .is_some_and(|active| active.layer == command.layer);
            #[cfg(not(feature = "wallpaper-runtime"))]
            let adjusted_layer = false;
            let blend = direct_yuv
                || adjusted_layer
                || !command.opaque
                || opacity != 1.0
                || opacity_location.is_none()
                || command.corner_mask.is_some()
                || command.shadow_mask.is_some();
            let filter = match command.sampling {
                SurfaceSampling::ExactNearest => glow::NEAREST,
                SurfaceSampling::ScaledLinear => glow::LINEAR,
            } as i32;
            let plain = shader.plain.is_some()
                && !direct_yuv
                && !adjusted_layer
                && command.corner_mask.is_none()
                && command.shadow_mask.is_none();
            let merge = shader.active == plain
                && !direct_yuv
                && !adjusted_layer
                && pending.contiguous(command.vertex_start)
                && batch_state.texture == Some((texture, filter, command.opaque))
                && batch_state.opacity == Some(opacity.to_bits())
                && batch_state.corner == Some(command.corner_mask.map(|mask| mask.bits()))
                && batch_state.shadow == Some(command.shadow_mask.map(|mask| mask.bits()))
                && batch_state.blend == Some(blend);
            if !merge {
                draw_calls += pending.flush(self.gl);
            }
            if shader.select(plain) {
                batch_state.invalidate();
            }
            batch_state.set_blend(self.gl, blend);
            let sampler_active = sampler.select(filter, !direct_yuv && !adjusted_layer);
            if adjusted_layer {
                batch_state.invalidate();
            }

            #[cfg(feature = "vulkan-yuv")]
            if let Some(draw) = external.as_ref() {
                let opacity = if capture
                    && self.scene.capture_unattenuated_visual_group.is_some()
                    && self.scene.capture_unattenuated_visual_group == command.visual_group
                {
                    1.0
                } else {
                    self.scene
                        .presentation_opacities
                        .get(command_index)
                        .copied()
                        .unwrap_or(1.0)
                };
                self.bind_external_yuv(draw, &command, opacity, capture, target_space);
                batch_state.invalidate();
                texture_binds += 1;
            }
            if !direct_yuv {
                unsafe {
                    let opaque = command.opaque;
                    let (bind, filter_changed, alpha_changed) =
                        batch_state.texture_changes(texture, filter, opaque);
                    if bind {
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                        texture_binds += 1;
                    }
                    if filter_changed && !sampler_active {
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MIN_FILTER,
                            filter,
                        );
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MAG_FILTER,
                            filter,
                        );
                    }
                    if alpha_changed {
                        crate::egl_renderer::geometry::set_bound_texture_opaque_alpha(
                            self.gl, opaque,
                        );
                    }
                    let draw_opacity_location = if shader.active {
                        shader.plain.as_ref().map(|(_, location)| location)
                    } else {
                        opacity_location.as_ref()
                    };
                    if let Some(location) = draw_opacity_location {
                        let presentation_opacity = opacity;
                        if SceneBatchGlState::changed(
                            &mut batch_state.opacity,
                            presentation_opacity.to_bits(),
                        ) {
                            self.gl.uniform_1_f32(Some(location), presentation_opacity);
                        }
                    }
                    if SceneBatchGlState::changed(
                        &mut batch_state.corner,
                        command.corner_mask.map(|mask| mask.bits()),
                    ) && !shader.active
                    {
                        self.set_corner_mask_uniforms(&corner_locations, command.corner_mask);
                    }
                    if SceneBatchGlState::changed(
                        &mut batch_state.shadow,
                        command.shadow_mask.map(|mask| mask.bits()),
                    ) && !shader.active
                    {
                        self.set_shadow_uniforms(&shadow_locations, command.shadow_mask);
                    }
                }
            }
            #[cfg(feature = "wallpaper-runtime")]
            let adjusted = !direct_yuv
                && scene
                && self.scene.wallpaper_color.is_some()
                && self.draw_adjusted_wallpaper(
                    &command,
                    if self.scene.capture_unattenuated_visual_group.is_some()
                        && self.scene.capture_unattenuated_visual_group == command.visual_group
                    {
                        command.surface_alpha
                    } else {
                        self.scene
                            .presentation_opacities
                            .get(command_index)
                            .copied()
                            .unwrap_or(1.0)
                            * command.surface_alpha
                    },
                    target_space,
                )?;
            #[cfg(not(feature = "wallpaper-runtime"))]
            let adjusted = false;
            if adjusted {
                batch_state.invalidate();
                draw_calls += 1;
            } else if direct_yuv {
                unsafe {
                    self.gl.draw_arrays(
                        glow::TRIANGLES,
                        command.vertex_start as i32,
                        command.vertex_count as i32,
                    );
                }
                draw_calls += 1;
            } else {
                pending.append(command.vertex_start, command.vertex_count);
            }
            #[cfg(feature = "vulkan-yuv")]
            if direct_yuv {
                self.unbind_external_yuv(capture);
                batch_state.invalidate();
            }
            commands_executed += 1;
        }
        draw_calls += pending.flush(self.gl);
        sampler.select(0, false);
        if shader.select(false) {
            batch_state.invalidate();
        }
        batch_state.set_blend(self.gl, true);
        if batch_state.corner != Some(None) {
            self.set_corner_mask_uniforms(&corner_locations, None);
        }
        if batch_state.shadow != Some(None) {
            self.set_shadow_uniforms(&shadow_locations, None);
        }
        if current_scissor != initial_scissor {
            self.set_scissor_for_target_space(initial_scissor, target_space);
        }
        if let Some(log) = special_debug {
            eprintln!(
                "typhon.special_render scissor={initial_scissor:?} range={command_range:?} visibility_plan={use_visibility_plan} commands=[{}]",
                log.join(" ")
            );
        }
        self.scene.frame_stats.commands_considered = self
            .scene
            .frame_stats
            .commands_considered
            .saturating_add(commands_considered);
        self.scene.frame_stats.commands_executed = self
            .scene
            .frame_stats
            .commands_executed
            .saturating_add(commands_executed);
        self.scene.frame_stats.missing_required_decoration_resources = self
            .scene
            .frame_stats
            .missing_required_decoration_resources
            .saturating_add(missing_required_decoration_resources);
        self.scene.frame_stats.commands_rejected_outside_damage = self
            .scene
            .frame_stats
            .commands_rejected_outside_damage
            .saturating_add(commands_rejected_outside_damage);
        self.scene.frame_stats.texture_binds = self
            .scene
            .frame_stats
            .texture_binds
            .saturating_add(texture_binds);
        self.scene.frame_stats.draw_calls =
            self.scene.frame_stats.draw_calls.saturating_add(draw_calls);
        self.scene.frame_stats.draw_command_replays = self
            .scene
            .frame_stats
            .draw_command_replays
            .saturating_add(commands_executed);
        if uploaded {
            if scene {
                self.scene.frame_stats.scene_vbo_uploads =
                    self.scene.frame_stats.scene_vbo_uploads.saturating_add(1);
                self.scene.frame_stats.scene_vbo_upload_bytes = self
                    .scene
                    .frame_stats
                    .scene_vbo_upload_bytes
                    .saturating_add(upload_bytes);
            } else {
                self.scene.frame_stats.overlay_vbo_uploads =
                    self.scene.frame_stats.overlay_vbo_uploads.saturating_add(1);
                self.scene.frame_stats.overlay_vbo_upload_bytes = self
                    .scene
                    .frame_stats
                    .overlay_vbo_upload_bytes
                    .saturating_add(upload_bytes);
            }
        }
        Ok(())
    }

    pub(super) fn draw_capture_commands(
        &mut self,
        command_indices: &[usize],
        output_rect: OutputRect,
        target_domain: EffectRect,
        target_size: (u32, u32),
        framebuffer_origin: OutputFramebufferOrigin,
        host_timing_enabled: bool,
    ) -> RendererResult<ReplayCaptureExecutionDetail> {
        let target_space = crate::egl_renderer::lifecycle::LifecycleRenderTargetSpace::capture(
            self.output_target_space.output_size(),
            OutputRect::new(
                target_domain.x,
                target_domain.y,
                target_domain.width,
                target_domain.height,
            ),
            target_size,
            framebuffer_origin,
        );
        if !self.set_scissor_for_target_space(Some(output_rect), target_space) {
            self.set_scissor_for_target_space(None, target_space);
            return Ok(ReplayCaptureExecutionDetail::default());
        }
        let saved_visibility = std::mem::take(&mut self.scene.scene_visibility_plan);
        let repair = EglRect::new(
            output_rect.x as f32,
            output_rect.y as f32,
            output_rect.width as f32,
            output_rect.height as f32,
        );
        let visibility_start = host_timing_enabled.then(Instant::now);
        let capture_stats = plan_capture_visibility(
            &self.scene.commands,
            command_indices,
            repair,
            &self.scene.capture_unclipped_visual_groups,
            &mut self.scene.scene_visibility_plan,
        );
        let visibility_cpu_ns = monotonic_elapsed_ns(visibility_start);
        let commands_considered_before = self.scene.frame_stats.commands_considered;
        let commands_executed_before = self.scene.frame_stats.commands_executed;
        let draw_calls_before = self.scene.frame_stats.draw_calls;
        let draw_submit_start = host_timing_enabled.then(Instant::now);
        let result = self.draw_command_batch_with_visibility_and_range_in_target_space(
            true,
            Some(output_rect),
            false,
            None,
            true,
            target_space,
        );
        let draw_submit_cpu_ns = monotonic_elapsed_ns(draw_submit_start);
        unsafe { self.gl.disable(glow::SCISSOR_TEST) };
        self.scene.frame_stats.planner_commands_visited = self
            .scene
            .frame_stats
            .planner_commands_visited
            .saturating_add(capture_stats.commands_visited);
        self.scene.scene_visibility_plan = saved_visibility;
        let detail = ReplayCaptureExecutionDetail {
            planner_commands_visited: capture_stats.commands_visited,
            planner_commands_drawable: capture_stats.commands_drawable,
            commands_considered: self
                .scene
                .frame_stats
                .commands_considered
                .saturating_sub(commands_considered_before),
            commands_executed: self
                .scene
                .frame_stats
                .commands_executed
                .saturating_sub(commands_executed_before),
            draw_calls: self
                .scene
                .frame_stats
                .draw_calls
                .saturating_sub(draw_calls_before),
            visibility_cpu_ns,
            draw_submit_cpu_ns,
            ..Default::default()
        };
        result.map(|()| detail)
    }

    pub(in crate::egl_renderer) fn draw_capture_commands_for_regions(
        &mut self,
        command_indices: &[usize],
        output_rects: &[OutputRect],
        target_domain: EffectRect,
        target_size: (u32, u32),
        framebuffer_origin: OutputFramebufferOrigin,
        host_timing_enabled: bool,
    ) -> RendererResult<ReplayCaptureExecutionDetail> {
        let layout = replay_capture_region_layout(output_rects);
        self.scene.capture_execution_rects.clear();
        self.scene
            .capture_execution_rects
            .reserve(layout.execution_regions);
        for rect in layout.execution_region.rects() {
            self.scene.capture_execution_rects.push(OutputRect::new(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
            ));
        }
        self.scene.capture_unclipped_visual_groups.clear();
        if let Some(owner) = self.scene.capture_unclipped_presentation_owner {
            self.scene.capture_unclipped_visual_groups.extend(
                self.scene
                    .presentation_visual_group_owners
                    .iter()
                    .filter_map(|(group, command_owner)| {
                        (*command_owner == owner).then_some(*group)
                    }),
            );
        }
        let visibility_start = host_timing_enabled.then(Instant::now);
        let force_legacy = crate::egl_renderer::geometry::scene_execution_mode()
            == crate::egl_renderer::geometry::SceneExecutionMode::Legacy;
        let (
            plan_fallback,
            plan_executable,
            actual_region_tests,
            drawable_pairs,
            plan_commands_visited,
        ) = if force_legacy {
            (true, false, 0, 0, 0)
        } else {
            self.scene.effect_region_plan.build_capture_selected(
                &self.scene.commands,
                &self.scene.capture_execution_rects,
                command_indices,
                &self.scene.capture_unclipped_visual_groups,
            );
            let plan = &self.scene.effect_region_plan;
            self.scene.frame_stats.replay_capture_region_plan_builds = self
                .scene
                .frame_stats
                .replay_capture_region_plan_builds
                .saturating_add(1);
            self.scene.frame_stats.replay_capture_region_input_rects = self
                .scene
                .frame_stats
                .replay_capture_region_input_rects
                .saturating_add(plan.stats.input_rects);
            self.scene
                .frame_stats
                .replay_capture_region_normalized_rects = self
                .scene
                .frame_stats
                .replay_capture_region_normalized_rects
                .saturating_add(plan.stats.normalized_rects);
            (
                plan.fallback.is_some(),
                plan.is_executable_for(&self.scene.commands),
                plan.stats.command_repair_tests,
                plan.stats
                    .repairs
                    .iter()
                    .map(|repair| repair.commands_drawable)
                    .sum::<usize>(),
                plan.stats.outer_commands_visited,
            )
        };
        let visibility_cpu_ns = monotonic_elapsed_ns(visibility_start);
        let mut detail = ReplayCaptureExecutionDetail {
            execution_pixels: 0,
            materialization_rects: layout.materialization_rects,
            execution_regions: layout.execution_regions,
            disjoint_overflowed: layout.disjoint_overflowed,
            candidate_commands: command_indices.len(),
            scene_commands_total: self.scene.commands.len(),
            command_region_pairs: command_indices
                .len()
                .saturating_mul(layout.execution_regions),
            scene_scan_pairs: self
                .scene
                .commands
                .len()
                .saturating_mul(layout.execution_regions),
            visibility_cpu_ns,
            ..Default::default()
        };
        if !plan_fallback && plan_executable {
            let commands_considered_before = self.scene.frame_stats.commands_considered;
            let commands_executed_before = self.scene.frame_stats.commands_executed;
            let draw_calls_before = self.scene.frame_stats.draw_calls;
            let draw_submit_start = host_timing_enabled.then(Instant::now);
            self.draw_capture_region_plan(framebuffer_origin, target_domain, target_size)?;
            detail.planner_commands_visited = actual_region_tests;
            detail.planner_commands_drawable = drawable_pairs;
            detail.commands_considered = self
                .scene
                .frame_stats
                .commands_considered
                .saturating_sub(commands_considered_before);
            detail.commands_executed = self
                .scene
                .frame_stats
                .commands_executed
                .saturating_sub(commands_executed_before);
            detail.draw_calls = self
                .scene
                .frame_stats
                .draw_calls
                .saturating_sub(draw_calls_before);
            detail.draw_submit_cpu_ns = monotonic_elapsed_ns(draw_submit_start);
            self.scene.frame_stats.planner_commands_visited = self
                .scene
                .frame_stats
                .planner_commands_visited
                .saturating_add(actual_region_tests);
            self.scene.frame_stats.commands_drawable = self
                .scene
                .frame_stats
                .commands_drawable
                .saturating_add(drawable_pairs);
            return Ok(detail);
        }

        self.scene
            .frame_stats
            .replay_capture_region_legacy_fallbacks = self
            .scene
            .frame_stats
            .replay_capture_region_legacy_fallbacks
            .saturating_add(1);
        let texture_binds_before = self.scene.frame_stats.texture_binds;
        for rect_index in 0..self.scene.capture_execution_rects.len() {
            let output_rect = self.scene.capture_execution_rects[rect_index];
            let region_detail = self.draw_capture_commands(
                command_indices,
                output_rect,
                target_domain,
                target_size,
                framebuffer_origin,
                host_timing_enabled,
            )?;
            detail.planner_commands_visited = detail
                .planner_commands_visited
                .saturating_add(region_detail.planner_commands_visited);
            detail.planner_commands_drawable = detail
                .planner_commands_drawable
                .saturating_add(region_detail.planner_commands_drawable);
            detail.commands_considered = detail
                .commands_considered
                .saturating_add(region_detail.commands_considered);
            detail.commands_executed = detail
                .commands_executed
                .saturating_add(region_detail.commands_executed);
            detail.draw_calls = detail.draw_calls.saturating_add(region_detail.draw_calls);
            detail.visibility_cpu_ns = detail
                .visibility_cpu_ns
                .saturating_add(region_detail.visibility_cpu_ns);
            detail.draw_submit_cpu_ns = detail
                .draw_submit_cpu_ns
                .saturating_add(region_detail.draw_submit_cpu_ns);
        }
        self.scene
            .frame_stats
            .replay_capture_actual_scene_commands_visited = self
            .scene
            .frame_stats
            .replay_capture_actual_scene_commands_visited
            .saturating_add(plan_commands_visited)
            .saturating_add(
                command_indices
                    .len()
                    .saturating_mul(layout.execution_regions),
            )
            .saturating_add(
                self.scene
                    .commands
                    .len()
                    .saturating_mul(layout.execution_regions),
            );
        self.scene
            .frame_stats
            .replay_capture_actual_command_region_tests = self
            .scene
            .frame_stats
            .replay_capture_actual_command_region_tests
            .saturating_add(actual_region_tests)
            .saturating_add(detail.planner_commands_visited)
            .saturating_add(
                command_indices
                    .len()
                    .saturating_mul(layout.execution_regions),
            );
        self.scene.frame_stats.replay_capture_actual_texture_binds = self
            .scene
            .frame_stats
            .replay_capture_actual_texture_binds
            .saturating_add(
                self.scene
                    .frame_stats
                    .texture_binds
                    .saturating_sub(texture_binds_before),
            );
        self.scene.frame_stats.replay_capture_actual_draw_calls = self
            .scene
            .frame_stats
            .replay_capture_actual_draw_calls
            .saturating_add(detail.draw_calls);
        Ok(detail)
    }

    pub(super) fn plan_scene_visibility(&mut self, scissor: Option<OutputRect>) {
        self.scene.plan_scene_visibility(scissor)
    }

    const fn is_required_decoration_layer(layer: EglDrawLayer) -> bool {
        matches!(
            layer,
            EglDrawLayer::SolidRgba(_) | EglDrawLayer::DecorationAsset(_)
        )
    }
}

/// `OBLIVION_ONE_DEBUG_SPECIAL=1` also logs what each scene draw pass did with
/// every surface command: drawn (with opacity), occluded, outside, or skipped
/// for a missing texture. The frame trace shows the scene; this shows the GPU.
fn special_debug_layer_name(layer: EglDrawLayer) -> String {
    match layer {
        EglDrawLayer::Surface(surface_id) => format!("s{surface_id}"),
        EglDrawLayer::DecorationAsset(asset) => format!("deco{asset:?}"),
        EglDrawLayer::SolidRgba(color) => format!("rgba{color:08x}"),
        EglDrawLayer::Solid(color) => format!("solid{color:?}"),
        other => format!("{other:?}"),
    }
}

fn special_workspace_render_debug_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("OBLIVION_ONE_DEBUG_SPECIAL").is_some_and(|value| value == "1")
    })
}

#[cfg(test)]
mod capture_target_scissor_tests {
    use super::*;

    #[test]
    fn draw_snapshot_preserves_opaque_predicate_without_owning_regions() {
        let bounds = EglRect::new(10.0, 20.0, 100.0, 80.0);
        let mut command = EglDrawCommand {
            surface_alpha: 1.0,
            layer: EglDrawLayer::Surface(42),
            visual_group: VisualGroupId::new(7),
            bounds,
            opaque_regions: vec![EglRect::new(10.0, 20.0, 50.0, 80.0)],
            presentation_clip: Some(EglRect::new(10.0, 20.0, 20.0, 20.0)),
            corner_mask: None,
            shadow_mask: None,
            vertex_start: 12,
            vertex_count: 6,
            sampling: SurfaceSampling::ScaledLinear,
        };
        let partial = SceneDrawSnapshot::from(&command);
        assert!(!partial.opaque);
        command.opaque_regions.push(bounds);
        let full = SceneDrawSnapshot::from(&command);
        assert!(full.opaque);
        assert_eq!(full.layer, command.layer);
        assert_eq!(full.visual_group, command.visual_group);
        assert_eq!(full.bounds, command.bounds);
        assert_eq!(full.sampling, command.sampling);
        assert_eq!(full.vertex_start, 12);
        assert_eq!(full.vertex_count, 6);
        drop(command);
        assert!(full.opaque);
        assert!(!partial.opaque);
        assert!(!std::mem::needs_drop::<SceneDrawSnapshot>());
    }

    #[test]
    fn scene_batch_state_reestablishes_unknown_and_changed_values() {
        use std::num::NonZeroU32;
        let a = glow::NativeTexture(NonZeroU32::new(1).unwrap());
        let b = glow::NativeTexture(NonZeroU32::new(2).unwrap());
        let mut state = SceneBatchGlState::default();
        assert_eq!(state.texture_changes(a, 1, false), (true, true, true));
        assert_eq!(state.texture_changes(a, 1, false), (false, false, false));
        assert_eq!(state.texture_changes(a, 2, false), (false, true, false));
        assert_eq!(state.texture_changes(a, 2, true), (false, false, true));
        assert_eq!(state.texture_changes(b, 2, true), (true, true, true));
        assert_eq!(state.texture_changes(a, 2, true), (true, true, true));
        assert!(SceneBatchGlState::changed(&mut state.corner, None));
        assert!(!SceneBatchGlState::changed(&mut state.corner, None));
        assert!(SceneBatchGlState::changed(&mut state.corner, Some([1; 5])));
        assert!(SceneBatchGlState::changed(&mut state.corner, None));
        assert!(SceneBatchGlState::changed(&mut state.shadow, Some([1; 11])));
        assert!(!SceneBatchGlState::changed(
            &mut state.shadow,
            Some([1; 11])
        ));
        assert!(SceneBatchGlState::changed(
            &mut state.opacity,
            0.0f32.to_bits()
        ));
        assert!(SceneBatchGlState::changed(
            &mut state.opacity,
            (-0.0f32).to_bits()
        ));
        state.invalidate();
        assert_eq!(state.texture_changes(a, 2, true), (true, true, true));
        assert!(SceneBatchGlState::changed(&mut state.corner, None));
        assert!(SceneBatchGlState::changed(&mut state.shadow, Some([1; 11])));
        assert!(SceneBatchGlState::changed(
            &mut state.opacity,
            (-0.0f32).to_bits()
        ));
    }

    #[test]
    fn capture_target_scissor_maps_origin_and_translated_full_domains() {
        let origin_domain = OutputRect::new(0, 0, 10, 8);
        assert_eq!(
            capture_target_gl_scissor_for_output_clip(origin_domain, origin_domain, (10, 8),),
            Some(CaptureTargetGlScissor {
                x: 0,
                y: 0,
                width: 10,
                height: 8,
            })
        );

        let translated_domain = OutputRect::new(73, 41, 131, 89);
        assert_eq!(
            capture_target_gl_scissor_for_output_clip(
                translated_domain,
                translated_domain,
                (131, 89),
            ),
            Some(CaptureTargetGlScissor {
                x: 0,
                y: 0,
                width: 131,
                height: 89,
            })
        );
    }

    #[test]
    fn capture_target_scissor_maps_each_domain_edge_to_local_gl_coordinates() {
        let domain = OutputRect::new(73, 41, 131, 89);
        let cases = [
            (
                "left edge",
                OutputRect::new(73, 49, 5, 4),
                CaptureTargetGlScissor {
                    x: 0,
                    y: 77,
                    width: 5,
                    height: 4,
                },
            ),
            (
                "right edge",
                OutputRect::new(199, 49, 5, 4),
                CaptureTargetGlScissor {
                    x: 126,
                    y: 77,
                    width: 5,
                    height: 4,
                },
            ),
            (
                "top edge",
                OutputRect::new(77, 41, 5, 1),
                CaptureTargetGlScissor {
                    x: 4,
                    y: 88,
                    width: 5,
                    height: 1,
                },
            ),
            (
                "bottom edge",
                OutputRect::new(77, 129, 5, 1),
                CaptureTargetGlScissor {
                    x: 4,
                    y: 0,
                    width: 5,
                    height: 1,
                },
            ),
        ];

        for (edge, output_clip, expected) in cases {
            assert_eq!(
                capture_target_gl_scissor_for_output_clip(output_clip, domain, (131, 89)),
                Some(expected),
                "unexpected GL scissor at the {edge}"
            );
        }
    }

    #[test]
    fn capture_target_scissor_preserves_half_open_one_pixel_intersections() {
        let domain = OutputRect::new(73, 41, 131, 89);
        assert_eq!(
            capture_target_gl_scissor_for_output_clip(
                OutputRect::new(203, 58, 8, 2),
                domain,
                (131, 89),
            ),
            Some(CaptureTargetGlScissor {
                x: 130,
                y: 70,
                width: 1,
                height: 2,
            })
        );
        assert_eq!(
            capture_target_gl_scissor_for_output_clip(
                OutputRect::new(80, 129, 3, 4),
                domain,
                (131, 89),
            ),
            Some(CaptureTargetGlScissor {
                x: 7,
                y: 0,
                width: 3,
                height: 1,
            })
        );
        assert_eq!(
            capture_target_gl_scissor_for_output_clip(
                OutputRect::new(204, 50, 1, 1),
                domain,
                (131, 89),
            ),
            None,
            "a clip starting at the half-open right edge has no intersection"
        );
    }

    #[test]
    fn capture_target_scissor_converts_the_presentation_clipped_repair() {
        let domain = OutputRect::new(20, 30, 40, 30);
        let repair = OutputRect::new(24, 34, 28, 22);
        let presentation_clip = OutputRect::new(30, 40, 18, 10);
        let effective_clip = intersect_output_rect(repair, presentation_clip)
            .expect("presentation clip intersects the repair");

        assert_eq!(
            capture_target_gl_scissor_for_output_clip(effective_clip, domain, (40, 30)),
            Some(CaptureTargetGlScissor {
                x: 10,
                y: 10,
                width: 18,
                height: 10,
            })
        );
    }
}
