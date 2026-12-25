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
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) wallpaper_dirty: bool,
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) wallpaper_full_damage: bool,
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) wallpaper_damage: Option<super::super::OutputDamage>,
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
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper_dirty: false,
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper_full_damage: false,
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper_damage: None,
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(in crate::egl_renderer) fn set_wallpaper_dirty(&mut self, dirty: bool, full_damage: bool) {
        self.wallpaper_dirty = dirty;
        self.wallpaper_full_damage = full_damage;
    }

    pub(in crate::egl_renderer) fn render(
        mut self,
        egl: &EglInstance,
        egl_display: egl::Display,
        mut request: EglSceneDrawRequest<'_>,
        buffer_age: super::super::damage::BufferAge,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
        mut primary_coverage: super::super::primary_coverage::PrimaryCoverage,
        previous_holes: super::super::OutputDamage,
    ) -> RendererResult<super::types::EglFrameOutcome> {
        #[cfg(feature = "vulkan-yuv")]
        self.resources
            .begin_external_yuv_frame(self.gl, egl, egl_display);
        self.effects.effect_resources.begin_checkpoint_frame();

        self.scene.current_scene_damage = None;
        self.scene.current_surface_damage = None;
        self.scene.capture_cursor = None;
        let begun = self.begin_frame(&request, framebuffer_origin)?;
        self.prepare_resources(egl, egl_display, &request, &begun)?;
        self.stage_capture_cursor(&request);
        let prepared_scene = self.prepare_scene(&mut request, &begun, framebuffer_origin);
        self.scene
            .note_cpu_geometry_capacity(std::time::Instant::now());
        let feedback_key = super::super::repaint_feedback::FeedbackKey {
            size: self.scene.current_size,
            topology: self.scene.scene_command_topology_generation,
            commands: self.scene.commands.len(),
        };
        if self.scene.repaint_gpu_timer.active()
            && request.frame_id.is_some()
            && request.window_preview.is_none()
            && !self.effects.capture_in_progress
        {
            self.scene.repaint_gpu_timer.feedback.set_key(feedback_key);
            self.scene.repaint_gpu_timer.collect(self.gl);
            let epoch = self.scene.repaint_gpu_timer.epoch();
            let weight = self.scene.repaint_gpu_timer.feedback.weight(epoch);
            let (samples, last_ns) = self.scene.repaint_gpu_timer.feedback.stats(epoch);
            self.scene
                .repaint_planner
                .set_learned_scissor_cost(Some(weight));
            self.scene.frame_stats.repaint_feedback_active = true;
            self.scene.frame_stats.repaint_feedback_scissor_pixels = weight;
            self.scene.frame_stats.repaint_feedback_matched_samples = samples;
            self.scene.frame_stats.repaint_feedback_last_gpu_ns = last_ns;
        }
        let mut planned = match self.plan_frame(&request, prepared_scene, buffer_age, !primary_coverage.is_complete())? {
            FramePlanOutcome::Skipped(outcome) => return Ok(outcome),
            FramePlanOutcome::Planned(planned) => planned,
        };

        if !primary_coverage.is_complete() {
            let compatible = matches!(planned.execution_plan.as_ref(), oblivion_one::effects::FrameExecutionPlan::LegacyScene)
                && !self.lifecycle.has_active_samples();
            if !compatible || !primary_coverage.constrain_repaint(&mut planned.plan,
                self.scene.current_size, previous_holes)
            {
                // A late blocker must not expose old holes. Rebuild all
                // pixels before deriving any effect consumer demand.
                primary_coverage = Default::default();
                planned.plan.mode = super::super::damage::RepaintMode::Full;
                planned.plan.repair_damage = super::super::OutputDamage::Full;
            }
        }
        self.plan_effect_demand(&request, &mut planned);
        let consumers = self.plan_consumers(&request, &mut planned);
        let realization = self.realize_consumers(egl, egl_display, &request, &planned, &consumers);
        if realization.is_err() {
            #[cfg(feature = "vulkan-yuv")]
            self.resources
                .finish_external_yuv_frame(self.gl, egl, egl_display);
        }
        realization?;
        super::super::resize_morph::render_pending(
            self.gl,
            self.scene,
            self.resources,
            self.scene.current_size,
        );
        let timing_slot = if request.frame_id.is_some()
            && !self.effects.capture_in_progress
            && request.window_preview.is_none()
            && self.scene.frame_stats.effect_instances_visible == 0
            && planned.plan.mode == super::super::damage::RepaintMode::Partial
            && !self.lifecycle.has_active_samples()
            && matches!(
                planned.execution_plan.as_ref(),
                oblivion_one::effects::FrameExecutionPlan::LegacyScene
            ) {
            self.scene.repaint_gpu_timer.begin(self.gl)
        } else {
            None
        };
        let draws_before = self.scene.frame_stats.draw_calls;
        let draw_result = self.execute_frame(&request, &planned, framebuffer_origin);
        #[cfg(feature = "vulkan-yuv")]
        self.resources
            .finish_external_yuv_frame(self.gl, egl, egl_display);
        if timing_slot.is_some() {
            let sample = super::super::repaint_feedback::RepaintGpuSample {
                key: feedback_key,
                epoch: self.scene.repaint_gpu_timer.epoch(),
                pixels: planned
                    .plan
                    .repair_damage
                    .pixels(feedback_key.size.0, feedback_key.size.1)
                    .unwrap_or(0),
                rects: self.scene.frame_stats.scissor_passes,
                draws: self
                    .scene
                    .frame_stats
                    .draw_calls
                    .saturating_sub(draws_before),
                legacy: self.scene.frame_stats.base_region_legacy_mode_frames != 0
                    || self.scene.frame_stats.base_region_legacy_fallbacks != 0,
                ns: 0,
            };
            self.scene.repaint_gpu_timer.end(
                self.gl,
                timing_slot,
                sample,
                draw_result.is_ok()
                    && !self.lifecycle.has_fallbacks()
                    && sample.rects == planned.plan.repair_damage.rect_count(),
            );
        }
        draw_result?;
        if let Some((x, y)) = crate::egl_renderer::effects::take_scene_trace_probe() {
            let final_damage = match planned.execution_plan.as_ref() {
                oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) => {
                    format!("{:?}", graph.final_damage.rects())
                }
                oblivion_one::effects::FrameExecutionPlan::LegacyScene => "legacy".to_string(),
            };
            eprintln!(
                "scene-plan frame={:?} mode={:?} age={:?} render={:?} repair={:?} final_damage={}",
                request.frame_id,
                planned.plan.mode,
                planned.plan.buffer_age,
                planned.plan.render_damage,
                planned.plan.repair_damage,
                final_damage
            );
            self.trace_probe_pixel(&request, x, y, framebuffer_origin);
        }
        Ok(self.settle_frame(planned, primary_coverage))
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
        let (w, h) = crate::egl_renderer::effects::scene_trace_probe_size();
        let w = w.min(request.width - x);
        let h = h.min(request.height - y);
        let bottom_row = match framebuffer_origin {
            super::super::OutputFramebufferOrigin::BottomLeft => request.height - y - h,
            _ => y,
        };
        let mut pixels = vec![0_u8; w as usize * h as usize * 4];
        unsafe {
            self.gl
                .bind_framebuffer(glow::READ_FRAMEBUFFER, self.scene.active_output_framebuffer);
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            self.gl.read_pixels(
                x as i32,
                bottom_row as i32,
                w as i32,
                h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
        }
        // Rows in top-down output order.
        let flip = matches!(
            framebuffer_origin,
            super::super::OutputFramebufferOrigin::BottomLeft
        );
        let row_at = |r: u32| {
            let src = if flip { h - 1 - r } else { r } as usize;
            &pixels[src * w as usize * 4..(src + 1) * w as usize * 4]
        };
        let first = row_at(0);
        if w == 1 && h == 1 {
            eprintln!(
                "scene-probe frame={:?} at={x},{y} rgba={},{},{},{}",
                request.frame_id, first[0], first[1], first[2], first[3]
            );
            return;
        }
        let mut sum = [0_u64; 3];
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        for r in 0..h {
            for px in row_at(r).chunks_exact(4) {
                for c in 0..3 {
                    sum[c] += u64::from(px[c]);
                    hash = (hash ^ u64::from(px[c])).wrapping_mul(0x100_0000_01b3);
                }
                ppm.extend_from_slice(&px[..3]);
            }
        }
        let n = u64::from(w) * u64::from(h);
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("typhon-probe");
        let _ = std::fs::create_dir_all(&dir);
        let frame = request.frame_id.unwrap_or(0);
        let _ = std::fs::write(dir.join(format!("{frame:08}.ppm")), &ppm);
        eprintln!(
            "scene-probe frame={:?} at={x},{y} size={w}x{h} mean={},{},{} hash={hash:016x}",
            request.frame_id,
            sum[0] / n,
            sum[1] / n,
            sum[2] / n
        );
    }
}
