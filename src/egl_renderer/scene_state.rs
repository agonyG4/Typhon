use super::*;
use crate::egl_renderer::geometry::{
    corner_mask_for_rect, push_draw_command, shadow_for_frame, subtract_corner_squares,
};
use crate::egl_renderer::scene::{push_special_workspace_dim_command, rgba_to_pixel};
use glow::HasContext;
use oblivion_one::window_shadows::WindowShadowStyle;

/// Where and how one window's drop shadow is inserted into the scene commands.
struct WindowShadowPlacement {
    command_start: usize,
    frame: EglRect,
    radius: f32,
    focused: bool,
    style: WindowShadowStyle,
    scale: f32,
    visual_group: Option<VisualGroupId>,
    output: (u32, u32, OutputFramebufferOrigin),
}

pub(in crate::egl_renderer) fn establish_scene_gl_state(
    gl: &glow::Context,
    output_size: (u32, u32),
    program: GlProgram,
    framebuffer: Option<glow::Framebuffer>,
) {
    unsafe {
        gl.bind_framebuffer(glow::FRAMEBUFFER, framebuffer);
        gl.viewport(0, 0, output_size.0 as i32, output_size.1 as i32);
        gl.use_program(Some(program));
        gl.active_texture(glow::TEXTURE0);
        gl.disable(glow::SCISSOR_TEST);
        gl.enable(glow::BLEND);
        gl.blend_func_separate(
            glow::ONE,
            glow::ONE_MINUS_SRC_ALPHA,
            glow::ONE,
            glow::ONE_MINUS_SRC_ALPHA,
        );
    }
}

/// Ordinary scene replay, composition, output, and checkpoint state.
pub(crate) struct SceneRenderState {
    pub(in crate::egl_renderer) program: GlProgram,
    pub(in crate::egl_renderer) scene_samplers: Option<[glow::Sampler; 2]>,
    pub(in crate::egl_renderer) plain_program: Option<(GlProgram, glow::UniformLocation)>,
    pub(in crate::egl_renderer) instanced_region_program: Option<InstancedRegionProgram>,
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) wallpaper_color: Option<super::wallpaper_color::Active>,
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) wallpaper_color_programs: super::wallpaper_color::Programs,
    pub(in crate::egl_renderer) presentation_opacity_location: Option<glow::UniformLocation>,
    pub(in crate::egl_renderer) corner_rect_location: Option<glow::UniformLocation>,
    pub(in crate::egl_renderer) corner_radius_location: Option<glow::UniformLocation>,
    pub(in crate::egl_renderer) shadow_box_location: Option<glow::UniformLocation>,
    pub(in crate::egl_renderer) shadow_window_location: Option<glow::UniformLocation>,
    pub(in crate::egl_renderer) shadow_params_location: Option<glow::UniformLocation>,
    pub(in crate::egl_renderer) scene_vertex_array: GlVertexArray,
    pub(in crate::egl_renderer) scene_vertex_buffer: GlBuffer,
    pub(in crate::egl_renderer) scene_vertex_buffer_capacity: usize,
    pub(in crate::egl_renderer) scene_vertex_stream: super::vertex_stream::VertexStream,
    pub(in crate::egl_renderer) scene_geometry_dirty: bool,
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) login_wallpaper_zoomed: bool,
    pub(super) cpu_geometry_trim_deadline: Option<std::time::Instant>,
    pub(in crate::egl_renderer) overlay_vertex_array: GlVertexArray,
    pub(in crate::egl_renderer) overlay_vertex_buffer: GlBuffer,
    pub(in crate::egl_renderer) overlay_vertex_buffer_capacity: usize,
    pub(in crate::egl_renderer) overlay_vertex_stream: super::vertex_stream::VertexStream,
    pub(in crate::egl_renderer) overlay_geometry_dirty: bool,
    pub(in crate::egl_renderer) current_framebuffer_origin: OutputFramebufferOrigin,
    pub(in crate::egl_renderer) current_size: (u32, u32),
    pub(in crate::egl_renderer) vertices: Vec<EglTexturedVertex>,
    pub(in crate::egl_renderer) commands: Vec<EglDrawCommand>,
    pub(in crate::egl_renderer) surface_quad_cache: super::scene::SurfaceQuadCache,
    pub(in crate::egl_renderer) capture_layers: Vec<super::effects::CaptureLayer>,
    pub(in crate::egl_renderer) capture_visual_groups: Vec<Option<VisualGroupId>>,
    pub(in crate::egl_renderer) capture_unclipped_visual_groups: Vec<VisualGroupId>,
    pub(in crate::egl_renderer) capture_execution_rects: Vec<OutputRect>,
    pub(in crate::egl_renderer) scene_command_topology_generation: u64,
    pub(in crate::egl_renderer) capture_metadata_generation: u64,
    pub(in crate::egl_renderer) cursor_vertices: Vec<EglTexturedVertex>,
    pub(in crate::egl_renderer) cursor_commands: Vec<EglDrawCommand>,
    pub(in crate::egl_renderer) presentation_opacities: Vec<f32>,
    pub(in crate::egl_renderer) cursor_presentation_opacities: Vec<f32>,
    /// Cursor for cursor-overlay screencopies of the current frame.
    pub(in crate::egl_renderer) capture_cursor: Option<CursorQuad>,
    pub(in crate::egl_renderer) presentation_visual_group_opacities: HashMap<VisualGroupId, f32>,
    pub(in crate::egl_renderer) presentation_visual_group_clips: HashMap<VisualGroupId, EglRect>,
    /// Rounded-corner masks for the scene commands being rebuilt.
    pub(in crate::egl_renderer) window_corner_masks:
        Vec<oblivion_one::window_corners::WindowCornerMask>,
    pub(in crate::egl_renderer) window_shadow_style: Option<WindowShadowStyle>,
    pub(in crate::egl_renderer) presentation_visual_group_owners: HashMap<VisualGroupId, u32>,
    pub(in crate::egl_renderer) scene_visibility_plan: Vec<EglVisibilityDecision>,
    pub(in crate::egl_renderer) checkpoint_command_surface_identities:
        HashMap<u32, super::resources::SurfaceDrawDiagnosticIdentity>,
    pub(in crate::egl_renderer) scene_region_plan: geometry::SceneRegionPlan,
    pub(in crate::egl_renderer) scene_region_cache: geometry::SceneRegionPlanCache,
    pub(in crate::egl_renderer) effect_region_plan: geometry::SceneRegionPlan,
    pub(in crate::egl_renderer) scene_cache_key: Option<EglSceneCacheKey>,
    pub(in crate::egl_renderer) presented_scene_key: Option<EglSceneCacheKey>,
    pub(in crate::egl_renderer) frame_surface_signatures: Vec<EglSceneSurfaceSignature>,
    pub(in crate::egl_renderer) checkpoint_command_arena: super::checkpoint::CheckpointCommandArena,
    pub(in crate::egl_renderer) checkpoint_trim_deadline: Option<std::time::Instant>,
    pub(in crate::egl_renderer) checkpoint_signature_scratch:
        rustc_hash::FxHashMap<u32, EglSceneSurfaceSignature>,
    pub(in crate::egl_renderer) presentation_owner_scratch: HashMap<u32, u32>,
    pub(in crate::egl_renderer) current_checkpoint_scene_causal_snapshot:
        Option<EglCheckpointSceneCausalSnapshot>,
    /// Scene damage of the frame being planned, before effect expansion: every
    /// output pixel whose scene content may differ from the last presented
    /// frame. `None` outside ordinary frame planning.
    pub(in crate::egl_renderer) current_scene_damage: Option<oblivion_one::effects::EffectRegion>,
    /// Per-surface part of `current_scene_damage`, in output pixels: where
    /// each surface's committed content may differ from the last presented
    /// frame. `None` when the frame has no damage authority.
    pub(in crate::egl_renderer) current_surface_damage:
        Option<rustc_hash::FxHashMap<u32, oblivion_one::effects::EffectRegion>>,
    pub(in crate::egl_renderer) damage_tracker: EglOutputDamageTracker,
    pub(in crate::egl_renderer) repaint_planner: PartialRepaintPlanner,
    pub(in crate::egl_renderer) repaint_gpu_timer: super::effects::RepaintGpuTimer,
    pub(in crate::egl_renderer) active_output_framebuffer: Option<glow::Framebuffer>,
    pub(in crate::egl_renderer) active_output_texture: Option<glow::Texture>,
    pub(in crate::egl_renderer) frame_stats: GlesSceneFrameStats,
    pub(in crate::egl_renderer) capture_unattenuated_visual_group: Option<VisualGroupId>,
    pub(in crate::egl_renderer) capture_unclipped_presentation_owner: Option<u32>,
    /// A window preview is composited onto transparency, not the opaque black
    /// output background, so translucent windows keep their alpha.
    pub(in crate::egl_renderer) clear_transparent: bool,
}

/// Read-only scene texture lookup view. Resource ownership stays with the
/// renderer; retained effect textures are resolved against the runtime pool.
pub(in crate::egl_renderer) struct SceneTextureSources<'a> {
    pub(in crate::egl_renderer) ordinary: ResourceTextureView<'a>,
    pub(in crate::egl_renderer) lifecycle: &'a HashMap<
        compositor::PresentationRetainedVisualPayloadId,
        LifecycleResolvedVisualResource,
    >,
}

impl SceneTextureSources<'_> {
    pub(in crate::egl_renderer) fn texture_for_layer(
        &self,
        layer: EglDrawLayer,
        effects: &EffectGlResourceCache,
    ) -> Option<glow::Texture> {
        match layer {
            EglDrawLayer::Solid(color) => self.ordinary.texture_for_frame(color),
            EglDrawLayer::SolidRgba(color) => self.ordinary.texture_for_solid_decoration(color),
            EglDrawLayer::DecorationAsset(asset_id) => {
                self.ordinary.texture_for_decoration_asset(asset_id)
            }
            EglDrawLayer::Surface(surface_id) => self.ordinary.texture_for_surface(surface_id),
            EglDrawLayer::LifecycleOverlay(_) => None,
            EglDrawLayer::LifecycleResolvedVisual(payload_id) => self
                .lifecycle
                .get(&payload_id)
                .and_then(|resource| effects.texture(resource.pooled_texture())),
            EglDrawLayer::ResizeMorph(root) => self.ordinary.texture_for_resize_morph(root),
            EglDrawLayer::Cursor => self.ordinary.cursor_texture(),
        }
    }
}

/// Transient output/checkpoint state intentionally restored after screenshots.
/// Command buffers, GL geometry, and resource caches are never copied here.
pub(in crate::egl_renderer) struct SceneCaptureSnapshot {
    current_framebuffer_origin: OutputFramebufferOrigin,
    current_size: (u32, u32),
    presented_scene_key: Option<EglSceneCacheKey>,
    current_checkpoint_scene_causal_snapshot: Option<EglCheckpointSceneCausalSnapshot>,
    current_scene_damage: Option<oblivion_one::effects::EffectRegion>,
    current_surface_damage: Option<rustc_hash::FxHashMap<u32, oblivion_one::effects::EffectRegion>>,
    damage_tracker: EglOutputDamageTracker,
    repaint_planner: PartialRepaintPlanner,
    frame_stats: GlesSceneFrameStats,
    active_output_framebuffer: Option<glow::Framebuffer>,
    active_output_texture: Option<glow::Texture>,
    capture_unattenuated_visual_group: Option<VisualGroupId>,
    capture_unclipped_presentation_owner: Option<u32>,
    clear_transparent: bool,
}

impl SceneCaptureSnapshot {
    pub(in crate::egl_renderer) fn take(scene: &SceneRenderState) -> Self {
        Self {
            current_framebuffer_origin: scene.current_framebuffer_origin,
            current_size: scene.current_size,
            presented_scene_key: scene.presented_scene_key,
            current_checkpoint_scene_causal_snapshot: scene
                .current_checkpoint_scene_causal_snapshot
                .clone(),
            current_scene_damage: scene.current_scene_damage.clone(),
            current_surface_damage: scene.current_surface_damage.clone(),
            damage_tracker: scene.damage_tracker.clone(),
            repaint_planner: scene.repaint_planner.clone(),
            frame_stats: scene.frame_stats,
            active_output_framebuffer: scene.active_output_framebuffer,
            active_output_texture: scene.active_output_texture,
            capture_unattenuated_visual_group: scene.capture_unattenuated_visual_group,
            capture_unclipped_presentation_owner: scene.capture_unclipped_presentation_owner,
            clear_transparent: scene.clear_transparent,
        }
    }

    pub(in crate::egl_renderer) fn restore(self, scene: &mut SceneRenderState) {
        scene.current_framebuffer_origin = self.current_framebuffer_origin;
        scene.current_size = self.current_size;
        scene.presented_scene_key = self.presented_scene_key;
        scene.current_checkpoint_scene_causal_snapshot =
            self.current_checkpoint_scene_causal_snapshot;
        scene.current_scene_damage = self.current_scene_damage;
        scene.current_surface_damage = self.current_surface_damage;
        scene.damage_tracker = self.damage_tracker;
        scene.repaint_planner = self.repaint_planner;
        scene.frame_stats = self.frame_stats;
        scene.active_output_framebuffer = self.active_output_framebuffer;
        scene.active_output_texture = self.active_output_texture;
        scene.capture_unattenuated_visual_group = self.capture_unattenuated_visual_group;
        scene.capture_unclipped_presentation_owner = self.capture_unclipped_presentation_owner;
        scene.clear_transparent = self.clear_transparent;
    }
}

impl SceneRenderState {
    pub(in crate::egl_renderer) fn establish_scene_state_for_framebuffer(
        &self,
        gl: &glow::Context,
        framebuffer: Option<glow::Framebuffer>,
    ) {
        establish_scene_gl_state(gl, self.current_size, self.program, framebuffer);
    }

    pub(in crate::egl_renderer) fn presentation_opacity_for_visual_group(
        &self,
        visual_group: Option<VisualGroupId>,
    ) -> f32 {
        visual_group
            .and_then(|group| {
                self.presentation_visual_group_opacities
                    .get(&group)
                    .copied()
            })
            .unwrap_or(1.0)
            .clamp(0.0, 1.0)
    }

    pub(in crate::egl_renderer) fn presentation_clip_for_visual_group(
        &self,
        visual_group: Option<VisualGroupId>,
    ) -> Option<EglRect> {
        visual_group.and_then(|group| self.presentation_visual_group_clips.get(&group).copied())
    }

    pub(in crate::egl_renderer) fn presentation_owner_for_visual_group(
        &self,
        visual_group: Option<VisualGroupId>,
    ) -> Option<u32> {
        visual_group.and_then(|group| self.presentation_visual_group_owners.get(&group).copied())
    }

    pub(in crate::egl_renderer) fn begin_effect_repaint(
        &mut self,
        gl: &glow::Context,
        plan: &RepaintPlan,
        framebuffer_origin: OutputFramebufferOrigin,
    ) -> RendererResult<Vec<OutputRect>> {
        self.establish_scene_state_for_framebuffer(gl, self.active_output_framebuffer);
        let clear_alpha = if self.clear_transparent { 0.0 } else { 1.0 };
        unsafe { gl.clear_color(0.0, 0.0, 0.0, clear_alpha) };
        let execution = plan
            .render_execution(self.current_size.0, self.current_size.1, framebuffer_origin)
            .ok_or_else(|| io::Error::other("effect repaint conversion failed"))?;
        let mut rects = Vec::new();
        match execution {
            RenderExecution::Full => unsafe {
                gl.disable(glow::SCISSOR_TEST);
                gl.clear(glow::COLOR_BUFFER_BIT);
                rects.push(OutputRect::new(
                    0,
                    0,
                    self.current_size.0,
                    self.current_size.1,
                ));
            },
            RenderExecution::Scissored { scissors, .. } => unsafe {
                gl.enable(glow::SCISSOR_TEST);
                for scissor in scissors {
                    gl.scissor(scissor[0], scissor[1], scissor[2], scissor[3]);
                    gl.clear(glow::COLOR_BUFFER_BIT);
                    if let Some(rect) =
                        gl_scissor_to_output_rect(scissor, self.current_size.1, framebuffer_origin)
                    {
                        rects.push(rect);
                    }
                }
                gl.disable(glow::SCISSOR_TEST);
            },
        }
        Ok(rects)
    }

    pub(in crate::egl_renderer) fn clear_effect_scene_work(
        &mut self,
        gl: &glow::Context,
        rects: &[OutputRect],
        framebuffer_origin: OutputFramebufferOrigin,
        composition_draw: EffectFramebufferTarget,
    ) -> RendererResult<()> {
        self.establish_scene_state_for_framebuffer(gl, composition_draw.framebuffer);
        let clear_alpha = if self.clear_transparent { 0.0 } else { 1.0 };
        unsafe {
            gl.clear_color(0.0, 0.0, 0.0, clear_alpha);
            gl.enable(glow::SCISSOR_TEST);
            for rect in rects {
                let y = match framebuffer_origin {
                    OutputFramebufferOrigin::BottomLeft => self
                        .current_size
                        .1
                        .saturating_sub(rect.y.max(0) as u32 + rect.height)
                        as i32,
                    OutputFramebufferOrigin::TopLeftScanout => rect.y,
                };
                gl.scissor(rect.x, y, rect.width as i32, rect.height as i32);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            gl.disable(glow::SCISSOR_TEST);
        }
        Ok(())
    }

    pub(in crate::egl_renderer) fn set_scene_scissor(
        &self,
        gl: &glow::Context,
        scissor: Option<OutputRect>,
    ) {
        unsafe {
            if let Some(rect) = scissor {
                let y = match self.current_framebuffer_origin {
                    OutputFramebufferOrigin::BottomLeft => self
                        .current_size
                        .1
                        .saturating_sub(rect.y.max(0) as u32 + rect.height)
                        as i32,
                    OutputFramebufferOrigin::TopLeftScanout => rect.y,
                };
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(rect.x, y, rect.width as i32, rect.height as i32);
            } else {
                gl.disable(glow::SCISSOR_TEST);
            }
        }
    }

    pub(in crate::egl_renderer) fn plan_scene_visibility(&mut self, scissor: Option<OutputRect>) {
        let repair = scissor
            .map(|rect| {
                EglRect::new(
                    rect.x as f32,
                    rect.y as f32,
                    rect.width as f32,
                    rect.height as f32,
                )
            })
            .unwrap_or_else(|| {
                EglRect::new(
                    0.0,
                    0.0,
                    self.current_size.0 as f32,
                    self.current_size.1 as f32,
                )
            });
        let stats =
            geometry::plan_visibility(&self.commands, repair, &mut self.scene_visibility_plan);
        self.frame_stats.planner_passes = self.frame_stats.planner_passes.saturating_add(1);
        self.frame_stats.planner_commands_visited = self
            .frame_stats
            .planner_commands_visited
            .saturating_add(stats.commands_visited);
        self.frame_stats.commands_drawable = self
            .frame_stats
            .commands_drawable
            .saturating_add(stats.commands_drawable);
        self.frame_stats.commands_rejected_outside_remaining = self
            .frame_stats
            .commands_rejected_outside_remaining
            .saturating_add(stats.commands_rejected_outside_remaining);
        self.frame_stats.commands_rejected_occluded = self
            .frame_stats
            .commands_rejected_occluded
            .saturating_add(stats.commands_rejected_occluded);
        self.frame_stats.opaque_rectangles_subtracted = self
            .frame_stats
            .opaque_rectangles_subtracted
            .saturating_add(stats.opaque_rectangles_subtracted);
        if stats.early_terminated {
            self.frame_stats.planner_early_terminations = self
                .frame_stats
                .planner_early_terminations
                .saturating_add(1);
        }
        if stats.overflow_fallback {
            self.frame_stats.region_fragmentation_overflow_fallbacks = self
                .frame_stats
                .region_fragmentation_overflow_fallbacks
                .saturating_add(1);
        }
        self.frame_stats.peak_region_piece_count = self
            .frame_stats
            .peak_region_piece_count
            .max(stats.peak_region_pieces);
    }
}

impl SceneRenderState {
    pub(in crate::egl_renderer) fn presentation_opacity_for_root(
        presentation_opacities: &[oblivion_one::presentation_animation::PresentationGroupOpacity],
        owner_root: u32,
    ) -> f32 {
        presentation_opacities
            .iter()
            .find(|entry| entry.root_surface_id == owner_root)
            .map_or(1.0, |entry| entry.opacity.get() as f32)
            .clamp(0.0, 1.0)
    }

    pub(in crate::egl_renderer) fn scene_cache_is_current(
        &self,
        candidate: EglSceneCacheKey,
    ) -> bool {
        self.scene_cache_key
            .is_some_and(|key| key.same_command_geometry(candidate))
    }

    #[cfg(test)]
    #[expect(
        clippy::too_many_arguments,
        reason = "hot EGL command rebuild path passes borrowed frame state directly to avoid transient config allocation"
    )]
    pub(in crate::egl_renderer) fn rebuild_scene_commands(
        &mut self,
        width: u32,
        height: u32,
        surfaces: &[RenderableSurface],
        decoration_instances: &[DecorationRenderInstance],
        popup_surface_ids: &[u32],
        content_generation: u64,
        output_scale: f64,
        output_scale_key: u32,
        surface_signatures: &[EglSceneSurfaceSignature],
        external_overlay_surface_ids: &[u32],
        presentation_geometry_signature: u64,
        presentation_opacities: &[oblivion_one::presentation_animation::PresentationGroupOpacity],
        presentation_clips: &[oblivion_one::presentation_animation::PresentationGroupClip],
        presentation_owner_roots_by_surface: &HashMap<u32, u32>,
        special_workspace_dim: compositor::SpecialWorkspaceDim,
        wallpaper_echo: Option<&compositor::WallpaperEcho>,
        framebuffer_origin: OutputFramebufferOrigin,
    ) {
        let key = EglSceneCacheKey::new_with_decorations_and_external_overlay_ids(
            width,
            height,
            content_generation,
            output_scale_key,
            surface_signatures,
            presentation_geometry_signature,
            external_overlay_surface_ids,
            decoration_instances,
            popup_surface_ids,
            framebuffer_origin,
        );
        self.rebuild_scene_commands_with_key(
            width,
            height,
            surfaces,
            decoration_instances,
            popup_surface_ids,
            output_scale,
            key,
            presentation_opacities,
            presentation_clips,
            presentation_owner_roots_by_surface,
            special_workspace_dim,
            wallpaper_echo,
            framebuffer_origin,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "hot EGL command rebuild path passes borrowed frame state directly to avoid transient config allocation"
    )]
    pub(in crate::egl_renderer) fn rebuild_scene_commands_with_key(
        &mut self,
        width: u32,
        height: u32,
        surfaces: &[RenderableSurface],
        decoration_instances: &[DecorationRenderInstance],
        popup_surface_ids: &[u32],
        output_scale: f64,
        candidate_key: EglSceneCacheKey,
        presentation_opacities: &[oblivion_one::presentation_animation::PresentationGroupOpacity],
        presentation_clips: &[oblivion_one::presentation_animation::PresentationGroupClip],
        presentation_owner_roots_by_surface: &HashMap<u32, u32>,
        special_workspace_dim: compositor::SpecialWorkspaceDim,
        wallpaper_echo: Option<&compositor::WallpaperEcho>,
        framebuffer_origin: OutputFramebufferOrigin,
    ) {
        self.frame_stats.orphan_decoration_count =
            compositor::WindowVisualGroup::orphan_decoration_count(surfaces, decoration_instances);
        self.vertices.clear();
        self.commands.clear();
        self.presentation_opacities.clear();
        self.presentation_visual_group_opacities.clear();
        self.presentation_visual_group_clips.clear();
        self.presentation_visual_group_owners.clear();
        self.scene_geometry_dirty = true;
        self.vertices.reserve((1 + surfaces.len()) * 6);
        self.commands.reserve(1 + surfaces.len());
        self.surface_quad_cache.begin(
            surfaces.len(),
            super::scene::surface_quad_cache_enabled() && wallpaper_echo.is_none(),
        );

        // A window preview has no output background behind the window.
        if !self.clear_transparent {
            push_output_background_command(
                &mut self.vertices,
                &mut self.commands,
                width,
                height,
                framebuffer_origin,
            );
            // Opacities are indexed by command, so the background needs its own
            // entry; without it every command read its successor's opacity.
            self.presentation_opacities.push(1.0);
        }

        let render_assignments =
            compositor::surface_render_space_assignments(surfaces, output_scale);
        let groups = compositor::WindowVisualGroup::stack_order_with_popups(
            surfaces,
            decoration_instances,
            popup_surface_ids,
        );
        let group_count = groups.len();
        let dim_group_index = special_workspace_dim.group_index(&groups, surfaces);
        for (group_index, group) in groups.into_iter().enumerate() {
            if dim_group_index == Some(group_index) {
                push_special_workspace_dim_command(
                    &mut self.vertices,
                    &mut self.commands,
                    width,
                    height,
                    special_workspace_dim,
                    framebuffer_origin,
                );
                self.presentation_opacities.push(1.0);
            }
            let command_start = self.commands.len();
            let visual_group = VisualGroupId::new(
                u32::try_from(group_index)
                    .unwrap_or(u32::MAX.saturating_sub(1))
                    .saturating_add(1),
            );
            for &surface_index in group.surface_indices() {
                let Some((surface, render_assignment)) = surfaces
                    .get(surface_index)
                    .zip(render_assignments.get(surface_index).cloned())
                else {
                    continue;
                };
                let echo_offset = wallpaper_echo
                    .filter(|echo| {
                        let owner_root = presentation_owner_roots_by_surface
                            .get(&surface.surface_id)
                            .copied()
                            .unwrap_or(surface.surface_id);
                        echo.owner_roots.contains(&owner_root)
                            && render_assignment.visual_clip.is_none()
                    })
                    .map(|echo| (echo.offset_x * output_scale).round() as i32);
                self.surface_quad_cache.push(
                    &mut self.vertices,
                    &mut self.commands,
                    width,
                    height,
                    surface,
                    render_assignment.clone(),
                    framebuffer_origin,
                    visual_group,
                );
                // The wallpaper's second copy, one workspace cell away.
                if let Some(offset) = echo_offset {
                    let target = render_assignment.target;
                    let mut echo_assignment = render_assignment;
                    echo_assignment.target = compositor::SurfaceTargetRect::new(
                        target.x().saturating_add(offset),
                        target.y(),
                        target.width(),
                        target.height(),
                    );
                    push_egl_surface_commands(
                        &mut self.vertices,
                        &mut self.commands,
                        width,
                        height,
                        surface,
                        echo_assignment,
                        framebuffer_origin,
                        visual_group,
                    );
                }
            }
            if let Some(decoration_index) = group.decoration_index()
                && let Some(instance) = decoration_instances.get(decoration_index)
            {
                push_egl_decoration_instance(
                    &mut self.vertices,
                    &mut self.commands,
                    width,
                    height,
                    instance,
                    output_scale,
                    framebuffer_origin,
                    visual_group,
                );
            }
            // Rounded window corners: mask every command of the group to the
            // window frame (decoration frame for SSD, window geometry for CSD).
            if !group.is_popup_group()
                && let Some(mask) = self
                    .window_corner_masks
                    .iter()
                    .find(|mask| mask.root_surface_id == group.root_surface_id())
                    .copied()
            {
                let scale = output_scale.max(0.01) as f32;
                let frame = if let Some(instance) = group
                    .decoration_index()
                    .and_then(|index| decoration_instances.get(index))
                {
                    let (x, y, w, h) = instance.scene_snapshot().bounds();
                    Some(EglRect::new(
                        x as f32 * scale,
                        y as f32 * scale,
                        w as f32 * scale,
                        h as f32 * scale,
                    ))
                } else {
                    group
                        .surface_indices()
                        .iter()
                        .copied()
                        .find(|&index| {
                            surfaces
                                .get(index)
                                .is_some_and(|surface| surface.surface_id == mask.root_surface_id)
                        })
                        .and_then(|index| {
                            Some((surfaces.get(index)?, render_assignments.get(index)?))
                        })
                        .and_then(|(surface, assignment)| {
                            csd_window_frame(
                                assignment.target,
                                (surface.width, surface.height),
                                surface
                                    .content_uv_extent
                                    .is_some_and(|extent| !extent.edge_extend),
                                mask.insets,
                                assignment
                                    .visual_clip
                                    .as_ref()
                                    .map(|aperture| aperture.logical_target()),
                                assignment
                                    .visual_clip
                                    .as_ref()
                                    .is_some_and(|clip| clip.edge_fill_targets().is_some()),
                                scale,
                            )
                        })
                };
                if let Some(frame) = frame
                    && let Some(corner) = corner_mask_for_rect(
                        frame,
                        mask.radius * scale,
                        width,
                        height,
                        framebuffer_origin,
                    )
                {
                    for command in &mut self.commands[command_start..] {
                        command.corner_mask = Some(corner);
                        subtract_corner_squares(&mut command.opaque_regions, frame, corner.radius);
                    }
                    if let Some(style) = self.window_shadow_style {
                        self.insert_window_shadow_command(WindowShadowPlacement {
                            command_start,
                            frame,
                            radius: corner.radius,
                            focused: mask.focused,
                            style,
                            scale,
                            visual_group,
                            output: (width, height, framebuffer_origin),
                        });
                    }
                }
            }
            let group_root = group.root_surface_id();
            let owner_root = presentation_owner_roots_by_surface
                .get(&group_root)
                .copied()
                .unwrap_or(group_root);
            let opacity = Self::presentation_opacity_for_root(presentation_opacities, owner_root);
            if let Some(visual_group) = visual_group {
                self.presentation_visual_group_owners
                    .insert(visual_group, owner_root);
                self.presentation_visual_group_opacities
                    .insert(visual_group, opacity);
                if let Some(clip) = presentation_clips
                    .iter()
                    .find(|clip| clip.root_surface_id == owner_root)
                    .and_then(|clip| clip.presented_clip)
                {
                    let scale = output_scale.max(0.01);
                    self.presentation_visual_group_clips.insert(
                        visual_group,
                        EglRect::new(
                            (clip.x() * scale) as f32,
                            (clip.y() * scale) as f32,
                            (clip.width() * scale) as f32,
                            (clip.height() * scale) as f32,
                        ),
                    );
                }
            }
            for _ in command_start..self.commands.len() {
                self.presentation_opacities.push(opacity);
            }
            let presentation_clip = visual_group
                .and_then(|visual_group| self.presentation_visual_group_clips.get(&visual_group))
                .copied();
            for command in &mut self.commands[command_start..] {
                command.presentation_clip = presentation_clip;
            }
            if opacity < 1.0 {
                for command in &mut self.commands[command_start..] {
                    command.opaque_regions.clear();
                }
            }
        }
        if dim_group_index == Some(group_count) {
            push_special_workspace_dim_command(
                &mut self.vertices,
                &mut self.commands,
                width,
                height,
                special_workspace_dim,
                framebuffer_origin,
            );
            self.presentation_opacities.push(1.0);
        }

        self.surface_quad_cache.finish();
        let (hits, misses, bypasses, suspended) = self.surface_quad_cache.counters();
        self.frame_stats.draw_command_surface_cache_hits = hits;
        self.frame_stats.draw_command_surface_cache_misses = misses;
        self.frame_stats.draw_command_surface_cache_bypasses = bypasses;
        self.frame_stats.draw_command_surface_cache_suspended = suspended;
        self.scene_cache_key = Some(candidate_key);
        self.scene_command_topology_generation =
            self.scene_command_topology_generation.wrapping_add(1);
        self.refresh_capture_command_metadata();
    }

    /// Inserts the drop shadow of one window at `command_start`, so it is drawn
    /// directly below that window group's own commands.
    fn insert_window_shadow_command(&mut self, placement: WindowShadowPlacement) {
        let WindowShadowPlacement {
            command_start,
            frame,
            radius,
            focused,
            style,
            scale,
            visual_group,
            output: (width, height, framebuffer_origin),
        } = placement;
        let Some((quad, shadow)) = shadow_for_frame(
            frame,
            radius,
            style.offset_y * scale,
            style.range * scale,
            style.power,
            width,
            height,
            framebuffer_origin,
        ) else {
            return;
        };
        let layer = EglDrawLayer::SolidRgba(rgba_to_pixel(style.premultiplied_rgba(focused)));
        push_draw_command(
            &mut self.vertices,
            &mut self.commands,
            layer,
            quad,
            width,
            height,
            framebuffer_origin,
        );
        let last = self.commands.len() - 1;
        self.commands[last].shadow_mask = Some(shadow);
        self.commands[last].visual_group = visual_group;
        self.commands[command_start..].rotate_right(1);
    }

    pub(in crate::egl_renderer) fn rebuild_lifecycle_marker_commands(
        &mut self,
        lifecycle: &LifecycleSceneSample,
        insertions: &[(
            oblivion_one::presentation_animation::PresentationRetainedVisualIdentity,
            usize,
        )],
        output_scale: f64,
    ) {
        if insertions.is_empty()
            && !self
                .commands
                .iter()
                .any(|command| matches!(command.layer, EglDrawLayer::LifecycleOverlay(_)))
        {
            return;
        }
        let mut base_commands = Vec::with_capacity(self.commands.len());
        let mut base_opacities = Vec::with_capacity(self.presentation_opacities.len());
        let mut had_markers = false;
        for (command_index, command) in self.commands.drain(..).enumerate() {
            if matches!(command.layer, EglDrawLayer::LifecycleOverlay(_)) {
                had_markers = true;
                continue;
            }
            base_commands.push(command);
            base_opacities.push(
                self.presentation_opacities
                    .get(command_index)
                    .copied()
                    .unwrap_or(1.0),
            );
        }

        let scale = output_scale.max(0.01);
        let mut seen_identities = std::collections::HashSet::with_capacity(insertions.len());
        let mut markers = insertions
            .iter()
            .filter_map(|(identity, insertion_group)| {
                if !seen_identities.insert(*identity) {
                    return None;
                }
                let sample = lifecycle
                    .samples
                    .iter()
                    .find(|sample| sample.presentation_identity == *identity)?;
                let bounds = lifecycle_visual_transition_bounds(
                    sample.effect,
                    sample.visual_group,
                    sample.progress,
                )?;
                Some((
                    *insertion_group,
                    EglDrawCommand {
                        surface_alpha: 1.0,
                        layer: EglDrawLayer::LifecycleOverlay(*identity),
                        visual_group: None,
                        bounds: EglRect::new(
                            (bounds.x() * scale) as f32,
                            (bounds.y() * scale) as f32,
                            (bounds.width() * scale) as f32,
                            (bounds.height() * scale) as f32,
                        ),
                        opaque_regions: Vec::new(),
                        presentation_clip: None,
                        corner_mask: None,
                        shadow_mask: None,
                        vertex_start: 0,
                        vertex_count: 0,
                        sampling: SurfaceSampling::ExactNearest,
                    },
                ))
            })
            .collect::<Vec<_>>();
        markers.sort_by_key(|(insertion_group, _)| *insertion_group);

        let mut commands = Vec::with_capacity(base_commands.len().saturating_add(markers.len()));
        let mut opacities = Vec::with_capacity(commands.capacity());
        let mut next_marker = 0usize;
        for (command_index, command) in base_commands.into_iter().enumerate() {
            if let Some(group) = command.visual_group {
                let group_index =
                    usize::try_from(group.get().saturating_sub(1)).unwrap_or(usize::MAX);
                while markers
                    .get(next_marker)
                    .is_some_and(|(insertion_group, _)| *insertion_group <= group_index)
                {
                    commands.push(markers[next_marker].1.clone());
                    opacities.push(1.0);
                    next_marker = next_marker.saturating_add(1);
                }
            }
            commands.push(command);
            opacities.push(base_opacities.get(command_index).copied().unwrap_or(1.0));
        }
        while next_marker < markers.len() {
            commands.push(markers[next_marker].1.clone());
            opacities.push(1.0);
            next_marker = next_marker.saturating_add(1);
        }
        self.commands = commands;
        self.presentation_opacities = opacities;
        if had_markers || !markers.is_empty() {
            // Lifecycle pixels can change while canonical surfaces stay fixed.
            // Treat every active marker frame as a topology boundary so cached
            // replay plans cannot silently retain a prior marker position.
            self.scene_command_topology_generation =
                self.scene_command_topology_generation.wrapping_add(1);
            self.refresh_capture_command_metadata();
        }
    }

    pub(in crate::egl_renderer) fn ensure_capture_command_metadata(&mut self) {
        // Generation zero is reserved for renderer/test setup paths that
        // populate the command vector directly instead of rebuilding it via
        // `rebuild_scene_commands`. Refresh those small projections on entry
        // so they cannot observe stale same-length metadata.
        if self.scene_command_topology_generation == 0
            || self.capture_metadata_generation != self.scene_command_topology_generation
            || self.capture_layers.len() != self.commands.len()
            || self.capture_visual_groups.len() != self.commands.len()
        {
            self.refresh_capture_command_metadata();
        }
    }

    fn refresh_capture_command_metadata(&mut self) {
        self.capture_layers.clear();
        self.capture_visual_groups.clear();
        self.capture_layers.reserve(self.commands.len());
        self.capture_visual_groups.reserve(self.commands.len());
        for command in &self.commands {
            self.capture_layers.push(match command.layer {
                EglDrawLayer::Surface(id) => super::effects::CaptureLayer::Surface(id),
                _ => super::effects::CaptureLayer::Other,
            });
            self.capture_visual_groups.push(command.visual_group);
        }
        self.capture_metadata_generation = self.scene_command_topology_generation;
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "overlay command emission keeps target, overlay, cursor, scale, and origin state explicit"
    )]
    pub(in crate::egl_renderer) fn rebuild_overlay_commands(
        &mut self,
        width: u32,
        height: u32,
        visual_state: DesktopVisualState,
        overlay_surfaces: &[RenderableSurface],
        client_cursor: Option<compositor::ClientCursorRenderState<'_>>,
        output_scale: f64,
        framebuffer_origin: OutputFramebufferOrigin,
        cursor_image: &CompositorCursorImage,
        cursor_size: Option<(u32, u32)>,
    ) {
        self.cursor_vertices.clear();
        self.cursor_commands.clear();
        self.cursor_presentation_opacities.clear();
        self.overlay_geometry_dirty = true;

        let render_assignments =
            compositor::surface_render_space_assignments(overlay_surfaces, output_scale);
        for (surface, render_assignment) in overlay_surfaces.iter().zip(render_assignments) {
            let command_start = self.cursor_commands.len();
            push_egl_surface_commands(
                &mut self.cursor_vertices,
                &mut self.cursor_commands,
                width,
                height,
                surface,
                render_assignment,
                framebuffer_origin,
                None,
            );
            self.cursor_presentation_opacities
                .extend(std::iter::repeat_n(
                    1.0,
                    self.cursor_commands.len().saturating_sub(command_start),
                ));
        }

        let cursor = client_cursor
            .map(|cursor| client_cursor_quad(cursor, output_scale))
            .or_else(|| visual_state.cursor
                .and_then(|position| theme_cursor_quad(position, cursor_image, cursor_size)));
        if let Some(quad) = cursor {
            push_draw_command_with_uv(
                &mut self.cursor_vertices,
                &mut self.cursor_commands,
                quad.layer,
                quad.rect,
                quad.uv,
                quad.sampling,
                width,
                height,
                framebuffer_origin,
            );
            self.cursor_presentation_opacities.push(quad.alpha);
        }
    }
}

/// One cursor sprite in output pixels, as software cursor composition draws
/// it. Also the source of the cursor a cursor-overlay screencopy adds to its
/// copy while the output shows the cursor on the hardware plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::egl_renderer) struct CursorQuad {
    pub(in crate::egl_renderer) alpha: f32,
    pub(in crate::egl_renderer) layer: EglDrawLayer,
    pub(in crate::egl_renderer) rect: EglRect,
    pub(in crate::egl_renderer) uv: EglUvRect,
    pub(in crate::egl_renderer) sampling: SurfaceSampling,
}

/// The theme cursor at an output-scaled pointer position, hotspot applied.
pub(in crate::egl_renderer) fn theme_cursor_quad(
    (cursor_x, cursor_y): (i32, i32),
    cursor_image: &CompositorCursorImage,
    cursor_size: Option<(u32, u32)>,
) -> Option<CursorQuad> {
    let cursor_size = cursor_size?;
    let (top_left_x, top_left_y) = cursor_image.top_left(cursor_x, cursor_y);
    Some(CursorQuad {
        alpha: 1.0,
        layer: EglDrawLayer::Cursor,
        rect: EglRect::new(
            top_left_x as f32,
            top_left_y as f32,
            cursor_size.0 as f32,
            cursor_size.1 as f32,
        ),
        uv: EglUvRect::FULL,
        sampling: SurfaceSampling::ScaledLinear,
    })
}

/// A client cursor surface placed at its logical pointer position.
pub(in crate::egl_renderer) fn client_cursor_quad(
    cursor: compositor::ClientCursorRenderState<'_>,
    output_scale: f64,
) -> CursorQuad {
    let visual_target = compositor::SurfaceTargetRect::new(
        compositor::scale_logical_coordinate(
            cursor.logical_x.saturating_add(cursor.surface.x),
            output_scale,
        ),
        compositor::scale_logical_coordinate(
            cursor.logical_y.saturating_add(cursor.surface.y),
            output_scale,
        ),
        compositor::scale_logical_extent(cursor.surface.width, output_scale),
        compositor::scale_logical_extent(cursor.surface.height, output_scale),
    );
    let render_plan = compositor::surface_render_plan(cursor.surface, visual_target);
    let uv = EglUvRect::from_surface_uv_quad(render_plan.content_uv);
    CursorQuad {
        alpha: cursor.surface.alpha_factor(),
        layer: EglDrawLayer::Surface(cursor.surface.surface_id),
        rect: EglRect::new(
            render_plan.content_target.x() as f32,
            render_plan.content_target.y() as f32,
            render_plan.content_target.width() as f32,
            render_plan.content_target.height() as f32,
        ),
        uv,
        sampling: surface_sampling_for_plan(
            cursor.surface.buffer_size().width,
            cursor.surface.buffer_size().height,
            render_plan.content_target.x(),
            render_plan.content_target.y(),
            render_plan.content_target.width(),
            render_plan.content_target.height(),
            uv,
        ),
    }
}

const GEOMETRY_TRIM_IDLE_DELAY: std::time::Duration = std::time::Duration::from_secs(15);

fn geometry_trim_target<T>(values: &Vec<T>) -> Option<usize> {
    let element_bytes = std::mem::size_of::<T>();
    let target = values.len().saturating_mul(2).max(64);
    (element_bytes != 0
        && values.capacity() > target.saturating_mul(2)
        && values
            .capacity()
            .saturating_sub(target)
            .saturating_mul(element_bytes)
            >= 64 * 1024)
        .then_some(target)
}

fn trim_geometry_vec<T>(values: &mut Vec<T>) {
    if let Some(target) = geometry_trim_target(values) {
        values.shrink_to(target);
    }
}

impl SceneRenderState {
    // Capacity-only changes preserve geometry indices, cache keys and VBO contents.
    pub(in crate::egl_renderer) fn note_cpu_geometry_capacity(&mut self, now: std::time::Instant) {
        let excess = geometry_trim_target(&self.vertices).is_some()
            || geometry_trim_target(&self.commands).is_some()
            || geometry_trim_target(&self.capture_layers).is_some()
            || geometry_trim_target(&self.capture_visual_groups).is_some()
            || geometry_trim_target(&self.capture_unclipped_visual_groups).is_some()
            || geometry_trim_target(&self.capture_execution_rects).is_some()
            || geometry_trim_target(&self.presentation_opacities).is_some()
            || geometry_trim_target(&self.scene_visibility_plan).is_some();
        if excess {
            self.cpu_geometry_trim_deadline
                .get_or_insert(now + GEOMETRY_TRIM_IDLE_DELAY);
        } else {
            self.cpu_geometry_trim_deadline = None;
        }
    }

    pub(super) fn maintain_cpu_geometry_capacity(&mut self, now: std::time::Instant) {
        if !self
            .cpu_geometry_trim_deadline
            .is_some_and(|deadline| deadline <= now)
        {
            return;
        }
        self.cpu_geometry_trim_deadline = None;
        trim_geometry_vec(&mut self.vertices);
        trim_geometry_vec(&mut self.commands);
        trim_geometry_vec(&mut self.capture_layers);
        trim_geometry_vec(&mut self.capture_visual_groups);
        trim_geometry_vec(&mut self.capture_unclipped_visual_groups);
        trim_geometry_vec(&mut self.capture_execution_rects);
        trim_geometry_vec(&mut self.presentation_opacities);
        trim_geometry_vec(&mut self.scene_visibility_plan);
    }
}

#[cfg(test)]
mod geometry_residency_tests {
    use super::*;

    #[test]
    fn trim_preserves_live_geometry_and_growth_headroom() {
        let mut geometry = Vec::with_capacity(64 * 1024);
        geometry.extend(0..128_u32);
        let original = geometry.clone();
        trim_geometry_vec(&mut geometry);
        assert_eq!(geometry, original);
        assert!(geometry.capacity() >= 256);
        assert!(geometry.capacity() < 64 * 1024);
    }

    #[test]
    fn trim_does_not_churn_small_or_currently_large_geometry() {
        let mut small = Vec::<u32>::with_capacity(256);
        trim_geometry_vec(&mut small);
        assert_eq!(small.capacity(), 256);
        let mut large = Vec::<u32>::with_capacity(64 * 1024);
        large.resize(32 * 1024, 0);
        trim_geometry_vec(&mut large);
        assert_eq!(large.capacity(), 64 * 1024);
    }
}

impl SceneRenderState {
    pub(in crate::egl_renderer) fn destroy_gl_resources(&mut self, gl: &glow::Context) {
        #[cfg(feature = "wallpaper-runtime")]
        self.wallpaper_color_programs.destroy(gl);
        self.repaint_gpu_timer.destroy(gl);
        if let Some(instanced) = self.instanced_region_program.take() {
            unsafe {
                gl.delete_program(instanced.program);
            }
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderProgram,
                None,
            );
        }
        if let Some((program, _)) = self.plain_program.take() {
            unsafe {
                gl.delete_program(program);
            }
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderProgram,
                None,
            );
        }
        if let Some(samplers) = self.scene_samplers.take() {
            unsafe {
                for sampler in samplers {
                    gl.delete_sampler(sampler);
                }
            }
        }
        self.scene_vertex_stream.destroy(gl);
        self.overlay_vertex_stream.destroy(gl);
        unsafe {
            gl.delete_buffer(self.scene_vertex_buffer);
            gl.delete_vertex_array(self.scene_vertex_array);
            gl.delete_buffer(self.overlay_vertex_buffer);
            gl.delete_vertex_array(self.overlay_vertex_array);
            gl.delete_program(self.program);
        }
        for capacity in [
            self.scene_vertex_buffer_capacity,
            self.overlay_vertex_buffer_capacity,
        ] {
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::UploadBufferBacking,
                Some(capacity as u64),
            );
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::GlBufferObject,
                None,
            );
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::VertexArrayObject,
                None,
            );
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ShaderProgram,
            None,
        );
    }
}

/// Window frame of a client-side decorated root: its render target minus the
/// client's shadow insets (in buffer units, scaled to the target). An
/// interactive resize draws the committed buffer cropped by the preview box
/// (`visual_clip`); the corners and the shadow follow the cropped window, or
/// a shrinking window keeps a shadow aura at its old size. With `clip_filled`
/// the box is painted beyond the buffer too and is the frame.
fn csd_window_frame(
    target: compositor::SurfaceTargetRect,
    surface_size: (u32, u32),
    natural_scale: bool,
    insets: [f32; 4],
    visual_clip: Option<compositor::SurfaceTargetRect>,
    clip_filled: bool,
    scale: f32,
) -> Option<EglRect> {
    let [left, top, right, bottom] = insets;
    let (mut x0, mut y0, mut x1, mut y1) = if natural_scale {
        // A client-side decorated window in a maximize/fullscreen transition
        // is drawn 1:1 from the animated box's top-left, cropped by the box
        // and otherwise uncovered. The frame follows the drawn window, not
        // the box, or the shadow outlines an empty box around the content.
        let box_right = target.x() as f32 + target.width() as f32;
        let box_bottom = target.y() as f32 + target.height() as f32;
        (
            target.x() as f32 + left,
            target.y() as f32 + top,
            (target.x() as f32 + surface_size.0 as f32 - right).min(box_right),
            (target.y() as f32 + surface_size.1 as f32 - bottom).min(box_bottom),
        )
    } else {
        let sx = target.width() as f32 / surface_size.0.max(1) as f32;
        let sy = target.height() as f32 / surface_size.1.max(1) as f32;
        (
            target.x() as f32 + left * sx,
            target.y() as f32 + top * sy,
            target.x() as f32 + target.width() as f32 - right * sx,
            target.y() as f32 + target.height() as f32 - bottom * sy,
        )
    };
    if let Some(clip) = visual_clip.filter(|_| clip_filled) {
        x0 = clip.x() as f32;
        y0 = clip.y() as f32;
        x1 = x0 + clip.width() as f32;
        y1 = y0 + clip.height() as f32;
    } else if let Some(clip) = visual_clip {
        x0 = x0.max(clip.x() as f32);
        y0 = y0.max(clip.y() as f32);
        x1 = x1.min(clip.x() as f32 + clip.width() as f32);
        y1 = y1.min(clip.y() as f32 + clip.height() as f32);
    }
    let (width, height) = (x1 - x0, y1 - y0);
    (width > 0.0 && height > 0.0)
        .then(|| EglRect::new(x0 * scale, y0 * scale, width * scale, height * scale))
}

#[cfg(test)]
mod csd_window_frame_tests {
    use super::*;

    #[test]
    fn resize_preview_crops_the_frame_used_by_corners_and_shadow() {
        let target = compositor::SurfaceTargetRect::new(100, 50, 840, 640);
        // 20 px client shadow on every side around an 800x600 window.
        let insets = [20.0, 20.0, 20.0, 20.0];
        let frame = csd_window_frame(target, (840, 640), false, insets, None, false, 1.0).unwrap();
        assert_eq!(frame, EglRect::new(120.0, 70.0, 800.0, 600.0));
        // Shrinking to a 500x400 preview box crops the frame to the box.
        let clip = compositor::SurfaceTargetRect::new(120, 70, 500, 400);
        let frame =
            csd_window_frame(target, (840, 640), false, insets, Some(clip), false, 1.0).unwrap();
        assert_eq!(frame, EglRect::new(120.0, 70.0, 500.0, 400.0));
        // Growing past the committed window keeps the drawn window.
        let clip = compositor::SurfaceTargetRect::new(120, 70, 1000, 800);
        let frame =
            csd_window_frame(target, (840, 640), false, insets, Some(clip), false, 1.0).unwrap();
        assert_eq!(frame, EglRect::new(120.0, 70.0, 800.0, 600.0));
        // Unless the rest of the box is filled from the content's edges.
        let frame = csd_window_frame(target, (840, 640), false, insets, Some(clip), true, 1.0);
        assert_eq!(frame, Some(EglRect::new(120.0, 70.0, 1000.0, 800.0)));
    }

    #[test]
    fn natural_scale_transition_frames_the_drawn_content_not_the_box() {
        // Restoring from maximized: the box is still 1920x1040 while the
        // client already drew its 840x640 normal buffer (20 px shadow).
        let target = compositor::SurfaceTargetRect::new(0, 40, 1920, 1040);
        let insets = [20.0, 20.0, 20.0, 20.0];
        let frame = csd_window_frame(target, (840, 640), true, insets, None, false, 1.0).unwrap();
        assert_eq!(frame, EglRect::new(20.0, 60.0, 800.0, 600.0));
        // A box smaller than the content crops the frame at the box edge.
        let target = compositor::SurfaceTargetRect::new(100, 50, 500, 400);
        let frame = csd_window_frame(target, (840, 640), true, insets, None, false, 1.0).unwrap();
        assert_eq!(frame, EglRect::new(120.0, 70.0, 480.0, 380.0));
    }
}

/// GLES 3 sampler objects decouple filtering from imported texture state.
/// Do not use for external YUV or draws that own their GL state.
pub(super) fn create_scene_samplers(gl: &glow::Context) -> Option<[glow::Sampler; 2]> {
    if std::env::var_os("TYPHON_SCENE_SAMPLERS").is_some_and(|value| value == "0") {
        return None;
    }
    unsafe {
        let nearest = gl.create_sampler().ok()?;
        let linear = match gl.create_sampler() {
            Ok(sampler) => sampler,
            Err(_) => {
                gl.delete_sampler(nearest);
                return None;
            }
        };
        for (sampler, filter) in [(nearest, glow::NEAREST), (linear, glow::LINEAR)] {
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_MIN_FILTER, filter as i32);
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_MAG_FILTER, filter as i32);
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        }
        Some([nearest, linear])
    }
}

/// Shader specialization is opt-in until A/B GPU timing verifies a win over
/// the driver's uniform-branch optimization on the active hardware.
pub(super) fn create_plain_scene_program(
    gl: &glow::Context,
) -> Option<(GlProgram, glow::UniformLocation)> {
    if std::env::var_os("TYPHON_PLAIN_SCENE_SHADER").is_none_or(|value| value != "1") {
        return None;
    }
    let program = super::program::create_plain_texture_program(gl).ok()?;
    if let Some(location) = unsafe { gl.get_uniform_location(program, "u_opacity") } {
        // Newly linked sampler uniforms are initialized to texture unit zero.
        Some((program, location))
    } else {
        unsafe {
            gl.delete_program(program);
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ShaderProgram,
            None,
        );
        None
    }
}

/// Experimental GLES3 instanced damage path, measured separately from normal
/// scene batching. Uniform storage is fixed to avoid per-frame GL allocation.
pub(in crate::egl_renderer) struct InstancedRegionProgram {
    pub(in crate::egl_renderer) program: GlProgram,
    pub(in crate::egl_renderer) rects: glow::UniformLocation,
    pub(in crate::egl_renderer) uv_dx: glow::UniformLocation,
    pub(in crate::egl_renderer) uv_dy: glow::UniformLocation,
    pub(in crate::egl_renderer) opacity: glow::UniformLocation,
}

pub(super) fn create_instanced_region_program(
    gl: &glow::Context,
) -> Option<InstancedRegionProgram> {
    if std::env::var_os("TYPHON_INSTANCED_DAMAGE").is_none_or(|value| value != "1") {
        return None;
    }
    let program = super::program::create_instanced_region_program(gl).ok()?;
    let result = (|| {
        let location = |name| unsafe { gl.get_uniform_location(program, name) };
        Some(InstancedRegionProgram {
            program,
            rects: location("u_rects[0]")?,
            uv_dx: location("u_uv_dx")?,
            uv_dy: location("u_uv_dy")?,
            opacity: location("u_opacity")?,
        })
    })();
    if result.is_none() {
        unsafe {
            gl.delete_program(program);
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ShaderProgram,
            None,
        );
    }
    result
}
