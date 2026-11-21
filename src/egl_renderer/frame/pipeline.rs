use khronos_egl as egl;

use super::super::{
    EglInstance, RendererResult,
    lifecycle::{LifecycleRenderState, LifecycleRenderTargetSpace},
    resources::RendererResourceState,
    scene_state::SceneRenderState,
};
use super::{planning::FramePlanOutcome, types::EglSceneDrawRequest};
use oblivion_one::cursor_theme::CompositorCursorImage;

/// One call's coordinator over the persistent renderer domains.
/// It is constructed at the renderer façade and never escapes `render`.
pub(in crate::egl_renderer) struct FramePipeline<'a> {
    pub(super) gl: &'a glow::Context,
    pub(super) cursor_image: &'a CompositorCursorImage,
    pub(super) scene: &'a mut SceneRenderState,
    pub(super) lifecycle: &'a mut LifecycleRenderState,
    pub(super) effects: &'a mut super::super::effects::EffectRuntime,
    pub(super) resources: &'a mut RendererResourceState,
    pub(super) output_target_space: LifecycleRenderTargetSpace,
}

impl<'a> FramePipeline<'a> {
    pub(in crate::egl_renderer) fn new(
        gl: &'a glow::Context,
        cursor_image: &'a CompositorCursorImage,
        scene: &'a mut SceneRenderState,
        lifecycle: &'a mut LifecycleRenderState,
        effects: &'a mut super::super::effects::EffectRuntime,
        resources: &'a mut RendererResourceState,
        output_target_space: LifecycleRenderTargetSpace,
    ) -> Self {
        effects.effect_resources.begin_scratch_activity_frame();
        Self {
            gl,
            cursor_image,
            scene,
            lifecycle,
            effects,
            resources,
            output_target_space,
        }
    }

    pub(in crate::egl_renderer) fn render(
        mut self,
        egl: &EglInstance,
        egl_display: egl::Display,
        mut request: EglSceneDrawRequest<'_>,
        buffer_age: super::super::damage::BufferAge,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
    ) -> RendererResult<super::types::EglFrameOutcome> {
        self.effects.effect_resources.begin_checkpoint_frame();

        self.scene.current_scene_damage = None;
        self.scene.current_surface_damage = None;
        self.scene.capture_cursor = None;
        let begun = self.begin_frame(&request, framebuffer_origin)?;
        self.prepare_resources(egl, egl_display, &request, &begun)?;
        self.stage_capture_cursor(&request);
        let prepared_scene = self.prepare_scene(&mut request, &begun, framebuffer_origin);
        let mut planned = match self.plan_frame(&request, prepared_scene, buffer_age)? {
            FramePlanOutcome::Skipped(outcome) => return Ok(outcome),
            FramePlanOutcome::Planned(planned) => planned,
        };

        self.plan_effect_demand(&request, &mut planned);
        let consumers = self.plan_consumers(&request, &mut planned);
        self.realize_consumers(egl, egl_display, &request, &planned, &consumers)?;
        self.execute_frame(&request, &planned, framebuffer_origin)?;
        if let Some((x, y)) = crate::egl_renderer::effects::take_scene_trace_probe() {
            self.trace_probe_pixel(&request, x, y, framebuffer_origin);
        }
        Ok(self.settle_frame(planned))
    }
}

impl<'a> FramePipeline<'a> {
    /// Reads one composited output pixel back for the scene trace, so a
    /// frame that lost a window on screen can be matched to its scene line.
    fn trace_probe_pixel(
        &mut self,
        request: &EglSceneDrawRequest<'_>,
        x: u32,
        y: u32,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
    ) {
        use glow::HasContext;
        if x >= request.width || y >= request.height {
            return;
        }
        let row = match framebuffer_origin {
            super::super::OutputFramebufferOrigin::BottomLeft => request.height - 1 - y,
            _ => y,
        };
        let mut pixel = [0_u8; 4];
        unsafe {
            self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, self.scene.active_output_framebuffer);
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            self.gl.read_pixels(
                x as i32,
                row as i32,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixel)),
            );
        }
        eprintln!(
            "scene-probe frame={:?} at={x},{y} rgba={},{},{},{}",
            request.frame_id, pixel[0], pixel[1], pixel[2], pixel[3]
        );
    }
}
