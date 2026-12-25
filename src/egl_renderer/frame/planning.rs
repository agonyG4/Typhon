use std::sync::Arc;

use glow::HasContext;
use khronos_egl as egl;
use oblivion_one::{
    compositor::{self, RenderableSurface},
    effects::{
        CompiledPrecomputedBackdropPlan, EffectExecutionDemand, FrameExecutionCompileOptions,
        FrameExecutionPlan, RenderPassKind, compile_shared_frame_execution_variants_with_options,
        configured_effect_demand_planner_policy,
    },
};

use super::super::{
    DamageTraceSnapshot, EffectRepaintProvenanceSnapshot, EglCheckpointSceneCausalSnapshot,
    EglSceneCacheKey, FrameTraceSummary, RendererResult, RepaintPlanTraceSnapshot,
    damage::{
        BufferAge, ClientCursorDamageState, DamageComplexityShadow, EglOutputDamageTracker,
        EglPresentedDamageState, OutputDamage, RepaintMode, RepaintPlan, merge_effect_damage,
        resolve_effect_execution_for_repaint_plan,
        resolve_effect_execution_for_repaint_plan_with_diagnostics,
    },
    effects::{EffectExecutionSelection, graph_metrics},
    geometry::{
        SceneExecutionMode, SurfaceConsumerPlan, add_surface_consumers_for_command_range,
        scene_execution_mode,
    },
    resources::{
        ResourceTelemetry, SurfaceBufferSourceDiagnostic, SurfaceDrawDiagnosticIdentity,
        SurfaceRenderBackendDiagnostic, surface::SurfaceResourceInputs,
    },
    scene_state::{client_cursor_quad, theme_cursor_quad},
};
use super::{
    pipeline::FramePipeline,
    telemetry,
    types::{CaptureCursorOverlay, EglFrameOutcome, EglSceneDrawRequest, FrameSkipReason},
};

/// Every value affecting the rounded mask or shadow footprint must be
/// included in the command-cache identity, including CSD frame insets.
fn fold_window_corner_signature(
    mut signature: u64,
    masks: &[oblivion_one::window_corners::WindowCornerMask],
) -> u64 {
    for mask in masks {
        for word in [
            u64::from(mask.root_surface_id),
            u64::from(mask.radius.to_bits()),
            u64::from(mask.focused),
        ]
        .into_iter()
        .chain(mask.insets.map(|inset| u64::from(inset.to_bits())))
        {
            signature = (signature ^ word).wrapping_mul(0x1000_0000_01b3);
        }
    }
    signature
}

#[cfg(test)]
#[test]
fn corner_signature_tracks_every_inset() {
    let mask = oblivion_one::window_corners::WindowCornerMask {
        root_surface_id: 1,
        radius: 12.0,
        insets: [0.0; 4],
        focused: true,
    };
    let base = fold_window_corner_signature(0x1234, &[mask]);
    for index in 0..4 {
        let mut changed = mask;
        changed.insets[index] = 3.5;
        assert_ne!(base, fold_window_corner_signature(0x1234, &[changed]));
    }
    assert_eq!(base, fold_window_corner_signature(0x1234, &[mask]));
}

/// Shell candidates still on the shared backdrop after validation.
fn shell_backdrop_consumers(
    scene: &compositor::ResolvedEffectScene,
) -> Vec<(oblivion_one::effects::EffectInstanceId, u64)> {
    scene
        .instances
        .iter()
        .filter(|instance| {
            instance.backdrop_reuse == compositor::EffectBackdropReuse::PrecomputedShellCandidate
        })
        .map(|instance| (instance.id, instance.signature))
        .collect()
}

/// Whether the cached shared backdrop was replayed from exactly the scene
/// prefix below this frame's backdrop point, so it holds this frame's pixels.
fn shared_backdrop_prefix_cached(
    scene: &compositor::ResolvedEffectScene,
    state: &super::super::scene_state::SceneRenderState,
    resources: &super::super::effects::EffectGlResourceCache,
    output_size: (u32, u32),
) -> bool {
    let (Some(point), Some(snapshot), Some(key)) = (
        scene.shared_backdrop_point,
        state.current_checkpoint_scene_causal_snapshot.as_ref(),
        resources.stored_precomputed_backdrop_key(),
    ) else {
        return false;
    };
    let (prefix_end, _) = super::super::effects::composition_range_with_metadata(
        &state.commands,
        &state.capture_layers,
        &state.capture_visual_groups,
        point.anchor,
        Some(point.visual_group),
        compositor::EffectAnchorScope::VisualGroup,
    );
    snapshot.output_size == output_size
        && prefix_end <= snapshot.commands.len()
        && key.matches_prefix(output_size, &snapshot.commands[..prefix_end])
}

/// Keeps a shell layer blur on the shared below-windows backdrop only while no
/// command drawn between that backdrop point and the layer touches the
/// layer's own bounds. Inside its bounds the shared backdrop then holds the
/// same pixels as the live scene; only the blur's reach beyond the bar sees
/// the wallpaper instead of neighbouring windows. Any other candidate falls
/// back to the exact live capture, with a distinct signature so no retained
/// output crosses between the two backdrops.
fn shell_backdrop_validated_scene<'a>(
    scene: &'a compositor::ResolvedEffectScene,
    commands: &[super::super::geometry::EglDrawCommand],
    layers: &[super::super::effects::CaptureLayer],
    visual_groups: &[Option<compositor::VisualGroupId>],
) -> std::borrow::Cow<'a, compositor::ResolvedEffectScene> {
    let is_shell_candidate = |instance: &compositor::ResolvedEffectInstance| {
        instance.backdrop_reuse == compositor::EffectBackdropReuse::PrecomputedShellCandidate
    };
    if !scene.instances.iter().any(is_shell_candidate) {
        return std::borrow::Cow::Borrowed(scene);
    }
    let shared_enabled = super::super::effects::shared_backdrops_enabled();
    let point_start = scene
        .shared_backdrop_point
        .filter(|_| shared_enabled)
        .and_then(|point| {
            let (start, _) = super::super::effects::composition_range_with_metadata(
                commands,
                layers,
                visual_groups,
                point.anchor,
                Some(point.visual_group),
                compositor::EffectAnchorScope::VisualGroup,
            );
            (start < commands.len()).then_some(start)
        });
    let keeps_shared_backdrop = |instance: &compositor::ResolvedEffectInstance| {
        let Some(point_start) = point_start else {
            return false;
        };
        let (anchor_start, _) = super::super::effects::composition_range_with_metadata(
            commands,
            layers,
            visual_groups,
            instance.anchor,
            instance.visual_group,
            instance.anchor_scope,
        );
        let bounds = instance.target_bounds;
        let bounds =
            super::super::damage::OutputRect::new(bounds.x, bounds.y, bounds.width, bounds.height);
        point_start <= anchor_start
            && anchor_start <= commands.len()
            && commands[point_start..anchor_start]
                .iter()
                .all(|command| !command.bounds.intersects_output_rect(bounds))
    };
    if scene
        .instances
        .iter()
        .filter(|instance| is_shell_candidate(instance))
        .all(|instance| keeps_shared_backdrop(instance))
    {
        return std::borrow::Cow::Borrowed(scene);
    }
    let mut validated = scene.clone();
    for instance in &mut validated.instances {
        if is_shell_candidate(instance) && !keeps_shared_backdrop(instance) {
            demotion_diagnostic(instance, point_start, commands, layers, visual_groups);
            instance.backdrop_reuse = compositor::EffectBackdropReuse::Exact;
            instance.signature =
                instance.signature.wrapping_mul(0x0000_0100_0000_01b3) ^ 0x5348_454c_4c45_5843;
        }
    }
    std::borrow::Cow::Owned(validated)
}

/// The shared prefix can omit plain draw commands as well as other effects.
/// Validate against the renderer's actual order and the exact capture domain,
/// including the filter reach and grid alignment outside the visible window.
pub(in crate::egl_renderer) fn demote_window_backdrops_with_intervening_draws(
    scene: &compositor::ResolvedEffectScene,
    exact: &FrameExecutionPlan,
    plan: Option<&CompiledPrecomputedBackdropPlan>,
    state: &super::super::scene_state::SceneRenderState,
) -> Option<compositor::ResolvedEffectScene> {
    let plan = plan?;
    let FrameExecutionPlan::EffectGraph(exact) = exact else {
        return None;
    };
    let anchor_start = |anchor, group, scope| {
        super::super::effects::composition_range_with_metadata(
            &state.commands,
            &state.capture_layers,
            &state.capture_visual_groups,
            anchor,
            group,
            scope,
        )
        .0
    };
    let shared_start = anchor_start(
        plan.baseline_anchor,
        plan.baseline_visual_group,
        plan.baseline_anchor_scope,
    );
    let mut validated = None;
    for (index, instance) in scene.instances.iter().enumerate() {
        if instance.backdrop_reuse != compositor::EffectBackdropReuse::PrecomputedWindowCandidate
            || !plan
                .consumers
                .iter()
                .any(|consumer| consumer.instance == instance.id)
        {
            continue;
        }
        let exact_start = anchor_start(
            instance.anchor,
            instance.visual_group,
            instance.anchor_scope,
        );
        if exact_start == shared_start && exact_start < state.commands.len() {
            continue;
        }
        let intervening = state.commands.get(shared_start..exact_start);
        let domain = exact
            .passes
            .iter()
            .find(|pass| pass.instance == instance.id && pass.kind == RenderPassKind::SceneCapture)
            .and_then(|pass| pass.output)
            .and_then(|id| exact.textures.iter().find(|texture| texture.id == id))
            .map(|texture| texture.domain);
        if let (Some(commands), Some(domain)) = (intervening, domain)
            && exact_start < state.commands.len()
            && !commands.iter().any(|command| {
                command
                    .bounds
                    .intersects_output_rect(super::super::OutputRect::new(
                        domain.x,
                        domain.y,
                        domain.width,
                        domain.height,
                    ))
            })
        {
            continue;
        }
        validated.get_or_insert_with(|| scene.clone()).instances[index].backdrop_reuse =
            compositor::EffectBackdropReuse::Exact;
    }
    validated
}

/// Records, on a sample of demotions, which commands between the shared
/// backdrop point and a shell layer touched the layer and cost it the shared
/// backdrop (`astreactl effects retained`, `lastScene.demotions`).
fn demotion_diagnostic(
    instance: &compositor::ResolvedEffectInstance,
    point_start: Option<usize>,
    commands: &[super::super::geometry::EglDrawCommand],
    layers: &[super::super::effects::CaptureLayer],
    visual_groups: &[Option<compositor::VisualGroupId>],
) {
    if !super::super::effects::sample_demotion() {
        return;
    }
    let (anchor_start, _) = super::super::effects::composition_range_with_metadata(
        commands,
        layers,
        visual_groups,
        instance.anchor,
        instance.visual_group,
        instance.anchor_scope,
    );
    let bounds = instance.target_bounds;
    let bounds =
        super::super::damage::OutputRect::new(bounds.x, bounds.y, bounds.width, bounds.height);
    let hits = point_start
        .filter(|start| *start <= anchor_start && anchor_start <= commands.len())
        .map(|start| {
            commands[start..anchor_start]
                .iter()
                .enumerate()
                .filter(|(_, command)| command.bounds.intersects_output_rect(bounds))
                .map(|(index, command)| {
                    format!(
                        "#{} {:?} {:?} {:?}",
                        start + index,
                        command.layer,
                        command.visual_group,
                        command.bounds
                    )
                })
                .collect::<Vec<_>>()
        });
    super::super::effects::record_demotion(format!(
        "{:#x} point_start={point_start:?} anchor_start={anchor_start} commands={} hits={hits:?}",
        instance.id.get(),
        commands.len()
    ));
}

fn surface_draw_diagnostic_identity(surface: &RenderableSurface) -> SurfaceDrawDiagnosticIdentity {
    let dmabuf = surface.dmabuf_handle();
    let size = surface.buffer_size();
    SurfaceDrawDiagnosticIdentity {
        surface_id: surface.surface_id,
        generation: surface.generation,
        commit_sequence: surface.commit_sequence.get(),
        buffer_id: surface.buffer_id().get(),
        buffer_source: match surface.buffer_source() {
            oblivion_one::render_backend::buffer::SurfaceBufferSource::Shm => {
                SurfaceBufferSourceDiagnostic::Shm
            }
            oblivion_one::render_backend::buffer::SurfaceBufferSource::Dmabuf => {
                SurfaceBufferSourceDiagnostic::Dmabuf
            }
        },
        buffer_width: size.width,
        buffer_height: size.height,
        render_backend: match surface.render_backend {
            compositor::SurfaceRenderBackend::NativeWayland => {
                SurfaceRenderBackendDiagnostic::NativeWayland
            }
            compositor::SurfaceRenderBackend::Xwayland => SurfaceRenderBackendDiagnostic::Xwayland,
        },
        dmabuf_fourcc: dmabuf.map(|handle| handle.format().as_fourcc()),
        dmabuf_plane_count: dmabuf.map_or(0, |handle| handle.planes().len()),
        dmabuf_plane0_modifier: dmabuf
            .and_then(|handle| handle.planes().first())
            .map(|plane| plane.descriptor().modifier.0),
    }
}

fn effect_demand_plan_begin_seed(
    plan: &RepaintPlan,
    graph: &oblivion_one::effects::CompiledFrameGraph,
) -> oblivion_one::effects::EffectDemandPlanStats {
    oblivion_one::effects::EffectDemandPlanStats {
        repair_rect_count: plan.repair_damage.rect_count(),
        dependency_edge_count: graph.instances.iter().fold(0, |count, instance| {
            count.saturating_add(instance.dependencies.len())
        }),
        dependency_propagations: 0,
        planner_policy: configured_effect_demand_planner_policy(),
        max_instance_region_rect_count: 0,
        conservative_full: false,
        ..oblivion_one::effects::EffectDemandPlanStats::default()
    }
}

pub(super) struct FrameBeginState {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) output_scale_key: u32,
    pub(super) scaled_visual_state: compositor::DesktopVisualState,
    input_damage_trace: Option<DamageTraceSnapshot>,
}

#[derive(Clone, Copy)]
struct FrameDamageTraceState {
    input: Option<DamageTraceSnapshot>,
    scene: Option<DamageTraceSnapshot>,
    merged: Option<DamageTraceSnapshot>,
    initial_repaint: Option<RepaintPlanTraceSnapshot>,
    complexity_shadow: Option<DamageComplexityShadow>,
}

pub(super) struct PreparedSceneFrame {
    pub(super) output_damage: OutputDamage,
    pub(super) damage_state: EglPresentedDamageState,
    pub(super) candidate_scene_key: EglSceneCacheKey,
    trace: FrameDamageTraceState,
}

pub(super) enum FramePlanOutcome {
    Skipped(EglFrameOutcome),
    Planned(PlannedFrame),
}

pub(super) struct PlannedFrame {
    pub(super) plan: RepaintPlan,
    pub(super) execution_plan: Arc<FrameExecutionPlan>,
    pub(super) exact_execution_plan: Option<Arc<FrameExecutionPlan>>,
    pub(super) precomputed_backdrop: Option<Arc<CompiledPrecomputedBackdropPlan>>,
    pub(super) precomputed_eligible_instances: usize,
    pub(super) exact_effect_execution_demand: Option<EffectExecutionDemand>,
    pub(super) exact_effect_selection: Option<EffectExecutionSelection>,
    pub(super) damage_state: EglPresentedDamageState,
    pub(super) candidate_scene_key: EglSceneCacheKey,
    pub(super) effect_execution_demand: Option<EffectExecutionDemand>,
    pub(super) selected_effect_count: Option<usize>,
    pub(super) effect_selection: Option<EffectExecutionSelection>,
    trace: FrameDamageTraceState,
}

impl FramePipeline<'_> {
    pub(super) fn begin_frame(
        &mut self,
        request: &EglSceneDrawRequest<'_>,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
    ) -> RendererResult<FrameBeginState> {
        #[cfg(test)]
        let explicitly_traced_test = self.effects.effect_trace.enabled();
        self.effects.effect_trace = super::super::effects::EffectExecutionTrace::new(
            request.frame_id,
            request.render_generation,
            Some(request.scene_generation),
            Some(request.scene_signature),
        )
        .with_frame_trace(
            crate::egl_renderer::effects::scene_trace_frame_pending()
                && crate::egl_renderer::effects::exec_trace_requested(),
        );
        #[cfg(test)]
        {
            self.effects.effect_trace = self
                .effects
                .effect_trace
                .with_frame_trace(explicitly_traced_test);
        }
        if !self.effects.capture_in_progress {
            self.effects
                .effect_gpu_profiler
                .collect(self.gl, &self.effects.effect_trace);
        }
        self.effects.effect_trace.frame_boundary(
            "effect_scene_resolve",
            "begin",
            FrameTraceSummary::default(),
        );
        let width = request.width.max(1);
        let height = request.height.max(1);
        let input_damage_trace = self.effects.effect_trace.enabled().then(|| {
            DamageTraceSnapshot::from_optional(request.current_damage.as_ref(), width, height)
        });
        self.scene.current_framebuffer_origin = framebuffer_origin;
        self.lifecycle.begin_frame(request.lifecycle);
        let output_scale_key = compositor::output_scale_key(request.output_scale);
        let mut scaled_visual_state =
            compositor::scale_desktop_visual_state(request.visual_state, request.output_scale);
        if request.client_cursor.is_some() {
            scaled_visual_state.cursor = None;
        }
        self.scene.frame_stats = super::types::GlesSceneFrameStats::default();
        let effect_time = self.effects.effect_clock_elapsed_seconds();
        self.effects.effect_delta_seconds = if self.effects.effect_time_seconds == 0.0 {
            0.0
        } else {
            (effect_time - self.effects.effect_time_seconds).clamp(0.0, 0.25)
        };
        self.effects.effect_time_seconds = effect_time;
        self.effects.effect_output_scale = request.output_scale.max(0.0) as f32;
        // Active lifecycle captures are output independent. Retire stale
        // payloads before size-history cleanup so the cleanup preserves live
        // checked-out captures while dropping idle textures from old sizes.
        self.lifecycle.release_stale_visual_resources(self.effects);
        self.ensure_output_size(width, height)?;
        self.scene.frame_stats.effect_instances_visible = request
            .effects
            .instances
            .iter()
            .filter(|instance| !instance.region.is_empty())
            .count();
        self.effects.effect_trace.frame_boundary(
            "effect_scene_resolve",
            "end",
            FrameTraceSummary {
                scene_generation: Some(request.scene_generation),
                scene_signature: Some(request.scene_signature),
                visible_effect_count: Some(self.scene.frame_stats.effect_instances_visible),
                ..FrameTraceSummary::default()
            },
        );
        Ok(FrameBeginState {
            width,
            height,
            output_scale_key,
            scaled_visual_state,
            input_damage_trace,
        })
    }

    fn ensure_output_size(&mut self, width: u32, height: u32) -> RendererResult<()> {
        if self.scene.current_size == (width, height) {
            return Ok(());
        }

        self.scene.current_size = (width, height);
        self.scene.repaint_planner.resize((width, height));
        self.scene.scene_cache_key = None;
        self.effects.effect_resources.cleanup_size_history(self.gl);
        unsafe {
            self.gl.viewport(0, 0, width as i32, height as i32);
        }
        Ok(())
    }

    pub(super) fn prepare_resources(
        &mut self,
        egl: &super::super::EglInstance,
        egl_display: egl::Display,
        request: &EglSceneDrawRequest<'_>,
        frame: &FrameBeginState,
    ) -> RendererResult<()> {
        // A screen capture between two frames is neither the start nor the end
        // of a morph.
        if !self.effects.capture_in_progress && request.window_preview.is_none() {
            super::super::resize_morph::capture_old_windows(
                self.gl,
                self.scene,
                self.resources,
                request.resize_morphs,
                request.output_scale,
            );
        }
        self.resources.ensure_frame_resources(self.gl)?;
        self.resources.ensure_decoration_resources(
            self.gl,
            egl,
            egl_display,
            request
                .decoration_instances
                .iter()
                .chain(request.lifecycle_decorations.iter()),
            request.special_workspace_dim,
            request.window_shadow_style,
        )?;
        let capture_theme_cursor = matches!(
            request.capture_cursor,
            Some(CaptureCursorOverlay::Theme { .. })
        );
        if frame.scaled_visual_state.cursor.is_some() || capture_theme_cursor {
            self.resources
                .ensure_cursor_resource(self.gl, egl, egl_display, self.cursor_image)?;
        }
        // A capture-only client cursor is realized like a composited one; the
        // two never coexist because capture cursors are frozen only while the
        // output shows the cursor on the hardware plane.
        let cursor_surface = request
            .client_cursor
            .or(match request.capture_cursor {
                Some(CaptureCursorOverlay::Client(cursor)) => Some(cursor),
                _ => None,
            })
            .map(|cursor| cursor.surface);
        {
            let mut telemetry = ResourceTelemetry::new(&mut self.scene.frame_stats);
            self.resources.reconcile_surface_resource_lifetimes(
                self.gl,
                egl,
                egl_display,
                request.surfaces,
                request.lifecycle_surfaces,
                cursor_surface,
                &mut telemetry,
            )?;
        }
        if let Some(cursor) = cursor_surface {
            let mut cursor_consumers = SurfaceConsumerPlan::default();
            cursor_consumers.add_surface(cursor.surface_id);
            cursor_consumers.finish();
            let mut telemetry = ResourceTelemetry::new(&mut self.scene.frame_stats);
            self.resources.realize_surface_resources_for_consumers(
                self.gl,
                egl,
                egl_display,
                SurfaceResourceInputs {
                    canonical: request.surfaces,
                    lifecycle: request.lifecycle_surfaces,
                    client_cursor: Some(cursor),
                },
                &cursor_consumers,
                || false,
                &request.surface_resource_sync_states,
                &mut telemetry,
            )?;
        }
        Ok(())
    }

    /// Place the cursor a cursor-overlay screencopy adds to its copies of
    /// this frame. It is never drawn into the output.
    pub(super) fn stage_capture_cursor(&mut self, request: &EglSceneDrawRequest<'_>) {
        self.scene.capture_cursor = request.capture_cursor.and_then(|overlay| match overlay {
            CaptureCursorOverlay::Theme { x, y } => compositor::scale_desktop_visual_state(
                compositor::DesktopVisualState::with_cursor(x, y),
                request.output_scale,
            )
            .cursor
            .and_then(|position| {
                theme_cursor_quad(
                    position,
                    self.cursor_image,
                    self.resources.texture_view().cursor_size(),
                )
            }),
            CaptureCursorOverlay::Client(cursor) => {
                Some(client_cursor_quad(cursor, request.output_scale))
            }
        });
    }

    pub(super) fn prepare_scene(
        &mut self,
        request: &mut EglSceneDrawRequest<'_>,
        frame: &FrameBeginState,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
    ) -> PreparedSceneFrame {
        if self.effects.effect_gpu_profiler.stall_diagnostics_enabled() {
            self.scene.checkpoint_command_surface_identities = request
                .surfaces
                .iter()
                .map(|surface| {
                    (
                        surface.surface_id,
                        surface_draw_diagnostic_identity(surface),
                    )
                })
                .collect();
        } else {
            self.scene.checkpoint_command_surface_identities.clear();
        }
        let (base_surfaces, overlay_surfaces) = super::super::split_external_overlay_surfaces(
            request.surfaces,
            request.external_overlay_surface_ids,
        );

        let scene_surfaces = if request.external_overlay_surface_ids.is_empty() {
            request.surfaces
        } else {
            base_surfaces.as_slice()
        };
        let mut surface_signatures = std::mem::take(&mut self.scene.frame_surface_signatures);
        super::super::scene::fill_scene_surface_signatures(
            request.surfaces,
            &mut surface_signatures,
        );
        // The dim is a global output change; folding it into the presentation
        // signature invalidates the cached command list and the full output
        // damage exactly when the dim toggles or moves.
        let mut scene_presentation_signature = request
            .special_workspace_dim
            .fold_signature(request.presentation_visual_signature);
        // This is an output-only wallpaper crop, not a transformation of
        // lock surfaces, window coordinates, input or cursor geometry.
        #[cfg(feature = "wallpaper-runtime")]
        let login_zoom =
            request
                .wallpaper_output
                .and_then(|(_, paper, visible, _, zoom, locked)| {
                    if (!locked && !visible)
                        || zoom <= 1.0
                        || request.window_preview.is_some()
                        || self.effects.capture_in_progress
                    {
                        return None;
                    }
                    // While locked, only the compositor's opaque static texture may
                    // receive the crop; no provider or client surface fallback.
                    let layer = if locked {
                        self.resources
                            .wallpaper_pixel_source()
                            .map(|(layer, _)| layer)?
                    } else {
                        self.resources
                            .wallpaper_pixel_source()
                            .map(|(layer, _)| layer)
                            .or_else(|| paper.map(super::super::geometry::EglDrawLayer::Surface))?
                    };
                    Some((layer, zoom))
                });
        #[cfg(feature = "wallpaper-runtime")]
        if let Some((layer, zoom)) = login_zoom {
            let layer_key = match layer {
                super::super::geometry::EglDrawLayer::Surface(id) => u64::from(id) + 1,
                _ => 0,
            };
            scene_presentation_signature = (scene_presentation_signature
                ^ u64::from(zoom.to_bits())
                ^ layer_key.rotate_left(32))
            .wrapping_mul(0x1000_0000_01b3);
        }
        // Owner remapping changes group opacity and clipping even if the
        // presentation sample itself has not changed.
        for &owner in request.presentation_owner_root_surface_ids.iter() {
            scene_presentation_signature =
                (scene_presentation_signature ^ u64::from(owner)).wrapping_mul(0x1000_0000_01b3);
        }
        if let Some(echo) = request.wallpaper_echo {
            scene_presentation_signature = echo.fold_signature(scene_presentation_signature);
        }
        scene_presentation_signature = self
            .resources
            .resize_morphs
            .fold_signature(request.resize_morphs, scene_presentation_signature);
        if !request.window_corners.is_empty()
            && let Some(style) = request.window_shadow_style
        {
            scene_presentation_signature =
                (scene_presentation_signature ^ style.signature()).wrapping_mul(0x1000_0000_01b3);
        }
        // Corner radius or window-mode changes alter the drawn shape without
        // touching any surface, so they must invalidate cached commands.
        scene_presentation_signature =
            fold_window_corner_signature(scene_presentation_signature, request.window_corners);
        let candidate_scene_key = EglSceneCacheKey::new_with_decorations_and_external_overlay_ids(
            frame.width,
            frame.height,
            request.content_generation,
            frame.output_scale_key,
            &surface_signatures,
            scene_presentation_signature,
            request.external_overlay_surface_ids,
            request.decoration_instances,
            request.popup_surface_ids,
            framebuffer_origin,
        );
        let scene_changed = self.scene.presented_scene_key != Some(candidate_scene_key);
        let commands_changed = !self.scene.scene_cache_is_current(candidate_scene_key);
        let client_cursor_damage = request.client_cursor.map(|cursor| {
            ClientCursorDamageState::new(
                compositor::scale_logical_coordinate(
                    cursor.logical_x.saturating_add(cursor.surface.x),
                    request.output_scale,
                ),
                compositor::scale_logical_coordinate(
                    cursor.logical_y.saturating_add(cursor.surface.y),
                    request.output_scale,
                ),
                compositor::scale_logical_extent(cursor.surface.width, request.output_scale),
                compositor::scale_logical_extent(cursor.surface.height, request.output_scale),
                cursor.surface.generation,
                frame.width,
                frame.height,
            )
        });
        let damage_authority_available = request.current_damage.is_some();
        if crate::egl_renderer::effects::take_scene_trace_frame() {
            trace_scene_frame(request);
        }
        self.scene.current_surface_damage =
            (damage_authority_available && !request.effects.is_empty()).then(|| {
                surface_output_damage(
                    request.surfaces,
                    request.output_scale,
                    frame.width,
                    frame.height,
                )
            });
        #[cfg(feature = "wallpaper-runtime")]
        if scene_changed && (login_zoom.is_some() || self.scene.login_wallpaper_zoomed) {
            request.current_damage = Some(OutputDamage::Full);
        }
        #[cfg(feature = "wallpaper-runtime")]
        {
            self.scene.login_wallpaper_zoomed = login_zoom.is_some();
        }
        let output_damage = self.scene.damage_tracker.damage_for_frame(
            frame.width,
            frame.height,
            scene_changed,
            request.current_damage.take(),
            frame.scaled_visual_state,
            client_cursor_damage,
        );
        let output_damage = output_damage.union(
            self.lifecycle.damage_for_snapshot(
                request.lifecycle,
                (frame.width, frame.height),
                request.output_scale,
            ),
            frame.width,
            frame.height,
        );
        let (output_damage, contradictory_empty_damage) =
            super::super::resolve_scene_damage_authority(
                scene_changed,
                damage_authority_available,
                output_damage,
            );
        self.scene.frame_stats.contradictory_empty_damage = contradictory_empty_damage;
        let damage_state = EglOutputDamageTracker::candidate_state(
            frame.width,
            frame.height,
            frame.scaled_visual_state,
            client_cursor_damage,
            self.cursor_image,
        );

        if commands_changed {
            let mut presentation_owner_roots_by_surface =
                std::mem::take(&mut self.scene.presentation_owner_scratch);
            presentation_owner_roots_by_surface.clear();
            presentation_owner_roots_by_surface.extend(
                request
                    .surfaces
                    .iter()
                    .map(|surface| surface.surface_id)
                    .zip(request.presentation_owner_root_surface_ids.iter().copied()),
            );
            self.scene.frame_stats.scene_rebuilt = true;
            self.scene.window_shadow_style = request.window_shadow_style;
            self.scene.window_corner_masks.clear();
            self.scene
                .window_corner_masks
                .extend_from_slice(request.window_corners);
            self.scene.rebuild_scene_commands_with_key(
                frame.width,
                frame.height,
                scene_surfaces,
                request.decoration_instances,
                request.popup_surface_ids,
                request.output_scale,
                candidate_scene_key,
                request.presentation_opacities,
                request.presentation_clips,
                &presentation_owner_roots_by_surface,
                request.special_workspace_dim,
                request.wallpaper_echo,
                framebuffer_origin,
            );
            #[cfg(feature = "wallpaper-runtime")]
            if let Some((layer, zoom)) = login_zoom {
                use super::super::geometry::SurfaceSampling;
                for command in &mut self.scene.commands {
                    if command.layer != layer {
                        continue;
                    }
                    let start = command.vertex_start as usize;
                    let end = start + command.vertex_count as usize;
                    let Some(vertices) = self.scene.vertices.get_mut(start..end) else {
                        continue;
                    };
                    if vertices.is_empty() {
                        continue;
                    }
                    let mut lo = [f32::INFINITY; 2];
                    let mut hi = [f32::NEG_INFINITY; 2];
                    for vertex in vertices.iter() {
                        for axis in 0..2 {
                            lo[axis] = lo[axis].min(vertex.uv[axis]);
                            hi[axis] = hi[axis].max(vertex.uv[axis]);
                        }
                    }
                    for vertex in vertices {
                        for axis in 0..2 {
                            let center = (lo[axis] + hi[axis]) * 0.5;
                            vertex.uv[axis] = center + (vertex.uv[axis] - center) / zoom;
                        }
                    }
                    command.sampling = SurfaceSampling::ScaledLinear;
                }
            }
            super::super::resize_morph::replace_window_commands(
                self.gl,
                self.scene,
                self.resources,
                request.resize_morphs,
                request.output_scale,
                (frame.width, frame.height),
                framebuffer_origin,
            );
            presentation_owner_roots_by_surface.clear();
            self.scene.presentation_owner_scratch = presentation_owner_roots_by_surface;
        }
        self.scene.rebuild_lifecycle_marker_commands(
            request.lifecycle,
            request.lifecycle_marker_insertions,
            request.output_scale,
        );
        self.scene.rebuild_overlay_commands(
            frame.width,
            frame.height,
            frame.scaled_visual_state,
            &overlay_surfaces,
            request.client_cursor,
            request.output_scale,
            framebuffer_origin,
            self.cursor_image,
            self.resources.texture_view().cursor_size(),
        );
        let now = std::time::Instant::now();
        self.scene.checkpoint_command_arena.begin(now);
        if !request.effects.is_empty() {
            let snapshot = self
                .scene
                .current_checkpoint_scene_causal_snapshot
                .get_or_insert_with(|| EglCheckpointSceneCausalSnapshot {
                    output_size: (frame.width, frame.height),
                    commands: Vec::new(),
                    presentation_visual_group_owners: Default::default(),
                });
            snapshot.refresh_with_arena(
                (frame.width, frame.height),
                &self.scene.commands,
                &self.scene.vertices,
                &surface_signatures,
                &self.scene.presentation_opacities,
                &self.scene.presentation_visual_group_owners,
                &mut self.scene.checkpoint_signature_scratch,
                &mut self.scene.checkpoint_command_arena,
            );
            #[cfg(feature = "wallpaper-runtime")]
            if let Some((layer, revision)) = self.resources.wallpaper_pixel_source()
                && !snapshot.mark_native_wallpaper(layer, revision)
            {
                // A command without complete causal evidence cannot authorize
                // reuse of any wallpaper-dependent pixels.
                self.effects
                    .effect_resources
                    .invalidate_checkpoint_capture_contents();
            }
            self.scene.frame_stats.checkpoint_snapshot_builds = 1;
        } else {
            // The serial advances even on legacy/skipped frames. Invalidate
            // historical causal evidence, not GPU textures, when effects vanish.
            if let Some(mut snapshot) = self.scene.current_checkpoint_scene_causal_snapshot.take() {
                snapshot.recycle_tail(0, &mut self.scene.checkpoint_command_arena);
            }
            self.effects
                .effect_resources
                .invalidate_checkpoint_causal_state();
            self.scene.frame_stats.checkpoint_snapshot_bypasses = 1;
        }
        self.scene.frame_stats.checkpoint_arena_reused_commands =
            self.scene.checkpoint_command_arena.reused;
        self.scene.frame_stats.checkpoint_arena_reserved_bytes =
            self.scene.checkpoint_command_arena.reserved_bytes();
        // Deferred, periodic capacity maintenance, independent of frame count.
        let deadline = self
            .scene
            .checkpoint_trim_deadline
            .get_or_insert(now + std::time::Duration::from_secs(15));
        if now >= *deadline {
            *deadline = now + std::time::Duration::from_secs(15);
            if let Some(snapshot) = self.scene.current_checkpoint_scene_causal_snapshot.as_mut() {
                snapshot.trim_spare_capacity();
            }
            if self.scene.checkpoint_signature_scratch.capacity()
                > surface_signatures.len().saturating_mul(2).max(512)
            {
                self.scene.checkpoint_signature_scratch.shrink_to_fit();
            }
            if self.scene.presentation_owner_scratch.capacity()
                > surface_signatures.len().saturating_mul(2).max(512)
            {
                self.scene.presentation_owner_scratch.shrink_to_fit();
            }
            if surface_signatures.capacity() > surface_signatures.len().saturating_mul(2).max(512) {
                surface_signatures.shrink_to(surface_signatures.len());
            }
        }
        surface_signatures.clear();
        self.scene.frame_surface_signatures = surface_signatures;
        self.lifecycle.rebuild_visual_source_commands(
            request.lifecycle,
            request.lifecycle_surfaces,
            request.lifecycle_decorations,
            request.output_scale,
            self.scene.current_size,
            framebuffer_origin,
        );
        self.lifecycle.rebuild_lamp_commands(
            request.lifecycle,
            request.lifecycle_surfaces,
            request.lifecycle_decorations,
            request.output_scale,
            self.scene.current_size,
            framebuffer_origin,
        );
        self.lifecycle.rebuild_squash_commands(
            request.lifecycle,
            request.lifecycle_surfaces,
            request.lifecycle_decorations,
            request.output_scale,
            self.scene.current_size,
            framebuffer_origin,
        );
        #[cfg(feature = "wallpaper-runtime")]
        let output_damage = if self.wallpaper_dirty {
            // The native scene transition already repairs moving/revealed
            // windows. Union the exposed current wallpaper contribution;
            // do not replace or subtract from authoritative scene damage.
            let wallpaper_damage = if !self.wallpaper_full_damage
                && output_damage != OutputDamage::Full
                && (damage_authority_available || (!scene_changed && !commands_changed))
                && request.effects.is_empty()
                && request.lifecycle.samples.is_empty()
                && request.window_preview.is_none()
                && !self.effects.capture_in_progress
            {
                self.resources
                    .wallpaper_pixel_source()
                    .map_or(OutputDamage::Full, |(layer, _)| {
                        super::super::geometry::wallpaper_exposed_damage(
                            &self.scene.commands,
                            layer,
                            frame.width,
                            frame.height,
                        )
                    })
            } else {
                // Backdrops can read pixels under opaque windows. Source
                // switches, lifecycle/capture, or an unproven transition
                // retain the conservative full-output path.
                OutputDamage::Full
            };
            self.wallpaper_damage = Some(wallpaper_damage.clone());
            output_damage.union(wallpaper_damage, frame.width, frame.height)
        } else {
            output_damage
        };
        let scene_damage_trace =
            self.effects.effect_trace.enabled().then(|| {
                DamageTraceSnapshot::from_damage(&output_damage, frame.width, frame.height)
            });
        PreparedSceneFrame {
            output_damage,
            damage_state,
            candidate_scene_key,
            trace: FrameDamageTraceState {
                input: frame.input_damage_trace,
                scene: scene_damage_trace,
                merged: None,
                initial_repaint: None,
                complexity_shadow: None,
            },
        }
    }

    pub(super) fn plan_frame(
        &mut self,
        request: &EglSceneDrawRequest<'_>,
        prepared: PreparedSceneFrame,
        buffer_age: BufferAge,
        require_physical_commit: bool,
    ) -> RendererResult<FramePlanOutcome> {
        let width = self.scene.current_size.0;
        let height = self.scene.current_size.1;
        let effect_source_damage =
            super::super::effect_region_from_output_damage(&prepared.output_damage, width, height);
        self.scene.current_scene_damage = Some(effect_source_damage.clone());
        let output_bounds = oblivion_one::effects::EffectRect::new(0, 0, width, height)
            .expect("non-zero renderer dimensions must form valid effect bounds");
        self.effects.effect_trace.frame_boundary(
            "effect_graph_compile",
            "begin",
            telemetry::effect_trace_summary(self.scene, request.effects, None, None, None),
        );
        let _ = oblivion_one::effects::take_effect_dependency_cache_stats();
        let (
            execution_plan,
            exact_execution_plan,
            precomputed_backdrop,
            precomputed_eligible_instances,
        ) = if self.effects.failed_effect_generation
            == Some(self.effects.effect_registry_generation)
            && self.scene.frame_stats.effect_instances_visible != 0
        {
            self.scene.frame_stats.effect_fallbacks =
                self.scene.frame_stats.effect_fallbacks.saturating_add(1);
            self.scene.frame_stats.effect_instances_failed =
                self.scene.frame_stats.effect_instances_visible;
            self.scene.frame_stats.effect_failure_reason =
                Some(super::super::effects::EffectFailureReason::GraphCompile);
            (Arc::new(FrameExecutionPlan::LegacyScene), None, None, 0)
        } else {
            let debug_config = *super::super::effects::effect_debug_config();
            let terminal_kawase_fusion = super::super::effects::terminal_fusion_allowed()
                && super::super::effects::terminal_fusion_enabled(
                    self.effects.terminal_blur_fusion_policy,
                    self.effects.canonical_blur_semantics_policy,
                    debug_config.kawase_mode(),
                );
            let uncovered_scene;
            let scene_effects = if super::super::effects::effect_coverage_enabled() {
                request.effects
            } else {
                let mut scene = request.effects.clone();
                for instance in &mut scene.instances {
                    instance.coverage = None;
                }
                uncovered_scene = scene;
                &uncovered_scene
            };
            let effect_scene = shell_backdrop_validated_scene(
                scene_effects,
                &self.scene.commands,
                &self.scene.capture_layers,
                &self.scene.capture_visual_groups,
            );
            if super::super::effects::sample_effect_scene() {
                super::super::effects::record_effect_scene(
                    request.effects.shared_backdrop_point.is_some(),
                    request
                        .effects
                        .instances
                        .iter()
                        .zip(&effect_scene.instances)
                        .map(|(requested, validated)| {
                            format!(
                                "{:#x} {:?}->{:?} {:?}",
                                validated.id.get(),
                                requested.backdrop_reuse,
                                validated.backdrop_reuse,
                                validated.target_bounds
                            )
                        })
                        .collect(),
                );
            }
            let shell_consumers = shell_backdrop_consumers(&effect_scene);
            let mut shell_backdrop_static = !shell_consumers.is_empty()
                && shell_consumers == self.effects.shell_backdrop_consumers
                && shared_backdrop_prefix_cached(
                    &effect_scene,
                    self.scene,
                    &self.effects.effect_resources,
                    (width, height),
                );
            let compile = |effect_scene: &compositor::ResolvedEffectScene,
                           shell_backdrop_static| {
                compile_shared_frame_execution_variants_with_options(
                    effect_scene,
                    &effect_source_damage,
                    output_bounds,
                    &self.effects.effect_registry,
                    FrameExecutionCompileOptions {
                        precomputed_window_blur: self.effects.precomputed_window_blur_policy
                            == super::super::effects::PrecomputedWindowBlurPolicy::On
                            && super::super::effects::shared_backdrops_enabled(),
                        terminal_kawase_fusion,
                        checkpoint_dependency_pruning: self
                            .effects
                            .checkpoint_dependency_pruning_policy
                            == super::super::effects::CheckpointDependencyPruningPolicy::On
                            && debug_config.kawase_mode()
                                != super::super::effects::EffectDebugKawaseMode::Full,
                        shell_backdrop_static,
                    },
                )
            };
            let mut compiled = compile(&effect_scene, shell_backdrop_static);
            // The cached texture must also have been blurred the same way.
            if shell_backdrop_static
                && let Ok(variants) = &compiled
                && !variants.precomputed_backdrop.as_ref().is_some_and(|plan| {
                    self.effects
                        .effect_resources
                        .stored_precomputed_backdrop_key()
                        .is_some_and(|key| key.matches_blur(plan.blur, plan.working_space))
                })
            {
                shell_backdrop_static = false;
                compiled = compile(&effect_scene, shell_backdrop_static);
            }
            if let Ok(variants) = &compiled
                && let Some(validated) = demote_window_backdrops_with_intervening_draws(
                    &effect_scene,
                    variants.exact.as_ref(),
                    variants.precomputed_backdrop.as_deref(),
                    self.scene,
                )
            {
                compiled = compile(&validated, shell_backdrop_static);
            }
            self.effects.shell_backdrop_consumers = match &compiled {
                Ok(variants) => variants
                    .precomputed_backdrop
                    .as_ref()
                    .map(|plan| {
                        shell_consumers
                            .iter()
                            .copied()
                            .filter(|(id, _)| {
                                plan.consumers
                                    .iter()
                                    .any(|consumer| consumer.instance == *id)
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            match compiled {
                Ok(variants) => {
                    self.effects.effect_trace.checkpoint_dependency_pruning(
                        self.effects.checkpoint_dependency_pruning_policy.as_str(),
                        variants.checkpoint_dependency_pruning.stats.clone(),
                    );
                    let has_precomputed = variants.precomputed_backdrop.is_some();
                    let execution_plan = variants
                        .precomputed
                        .unwrap_or_else(|| Arc::clone(&variants.exact));
                    if let FrameExecutionPlan::EffectGraph(graph) = execution_plan.as_ref() {
                        telemetry::record_effect_graph_metrics(self.scene, graph_metrics(graph));
                    }
                    if has_precomputed {
                        (
                            execution_plan,
                            Some(variants.exact),
                            variants.precomputed_backdrop,
                            variants.eligible_instances,
                        )
                    } else {
                        (execution_plan, None, None, variants.eligible_instances)
                    }
                }
                Err(_) => {
                    self.effects.effect_trace.checkpoint_dependency_pruning(
                        self.effects.checkpoint_dependency_pruning_policy.as_str(),
                        Default::default(),
                    );
                    self.scene.frame_stats.effect_fallbacks =
                        self.scene.frame_stats.effect_fallbacks.saturating_add(1);
                    self.scene.frame_stats.effect_instances_failed =
                        self.scene.frame_stats.effect_instances_visible;
                    self.scene.frame_stats.effect_failure_reason =
                        Some(super::super::effects::EffectFailureReason::GraphCompile);
                    self.effects.failed_effect_generation =
                        Some(self.effects.effect_registry_generation);
                    (Arc::new(FrameExecutionPlan::LegacyScene), None, None, 0)
                }
            }
        };
        let dependency_stats = oblivion_one::effects::take_effect_dependency_cache_stats();
        self.scene.frame_stats.blur_dependency_cache_hits = dependency_stats.hits;
        self.scene.frame_stats.blur_dependency_cache_misses = dependency_stats.misses;
        self.scene.frame_stats.blur_dependency_cache_bypasses = dependency_stats.bypasses;
        self.scene.frame_stats.blur_dependency_cache_admissions = dependency_stats.admissions;
        if matches!(execution_plan.as_ref(), FrameExecutionPlan::LegacyScene) {
            self.effects
                .effect_resources
                .clear_checkpoint_capture_cache();
        }
        let compiled_graph = match execution_plan.as_ref() {
            FrameExecutionPlan::EffectGraph(graph) => Some(graph),
            FrameExecutionPlan::LegacyScene => None,
        };
        let terminal_fusion_stats = compiled_graph.map_or((0, 0, 0), |graph| {
            (
                graph.stats.terminal_blur_fusion_candidates,
                graph.stats.terminal_blur_fusions,
                graph.stats.terminal_blur_passes_elided,
            )
        });
        let terminal_shader_variant = (terminal_fusion_stats.1 > 0).then(|| {
            super::super::effects::terminal_composite_shader_variant(
                self.effects.canonical_blur_semantics_policy,
                false,
            )
        });
        self.effects.effect_trace.terminal_blur_fusion(
            self.effects.terminal_blur_fusion_policy.as_str(),
            self.effects.canonical_blur_semantics_policy.as_str(),
            terminal_shader_variant,
            terminal_fusion_stats.0,
            terminal_fusion_stats.1,
            terminal_fusion_stats.2,
        );
        self.effects.effect_trace.frame_boundary(
            "effect_graph_compile",
            "end",
            telemetry::effect_trace_summary(
                self.scene,
                request.effects,
                None,
                compiled_graph,
                None,
            ),
        );
        let output_damage = match execution_plan.as_ref() {
            FrameExecutionPlan::LegacyScene => prepared.output_damage,
            FrameExecutionPlan::EffectGraph(graph) => {
                merge_effect_damage(prepared.output_damage, &graph.final_damage, width, height)
            }
        };
        let merged_damage_trace = self
            .effects
            .effect_trace
            .enabled()
            .then(|| DamageTraceSnapshot::from_damage(&output_damage, width, height));
        self.scene.repaint_planner.set_cost_scene_has_effects(
            self.scene.frame_stats.effect_instances_visible != 0
                || !matches!(execution_plan.as_ref(), FrameExecutionPlan::LegacyScene),
        );
        self.scene
            .repaint_planner
            .set_cost_command_bounds(&self.scene.commands);
        let (plan, complexity_shadow_trace) = if require_physical_commit {
            (
                self.scene
                    .repaint_planner
                    .plan_required_commit(output_damage, buffer_age),
                None,
            )
        } else if self.effects.effect_trace.enabled() {
            let (plan, shadow) = self
                .scene
                .repaint_planner
                .plan_with_damage_complexity_shadow(output_damage, buffer_age);
            (plan, Some(shadow))
        } else {
            (
                self.scene.repaint_planner.plan(output_damage, buffer_age),
                None,
            )
        };
        let trace = FrameDamageTraceState {
            merged: merged_damage_trace,
            complexity_shadow: complexity_shadow_trace,
            ..prepared.trace
        };
        if plan.mode == RepaintMode::Skip && !require_physical_commit {
            self.scene.frame_stats.surface_resource_candidates = request.surfaces.len();
            self.scene.frame_stats.surface_resource_deferred = request.surfaces.len();
            telemetry::record_effect_resource_metrics(self.scene, self.effects);
            telemetry::record_repaint_stats(self.scene, &plan);
            return Ok(FramePlanOutcome::Skipped(EglFrameOutcome::Skipped {
                reason: FrameSkipReason::NoLogicalDamage,
                stats: self.scene.frame_stats,
            }));
        }
        let initial_repaint_trace = self
            .effects
            .effect_trace
            .enabled()
            .then(|| RepaintPlanTraceSnapshot::from_plan(&plan, width, height));
        Ok(FramePlanOutcome::Planned(PlannedFrame {
            plan,
            execution_plan,
            exact_execution_plan,
            precomputed_backdrop,
            precomputed_eligible_instances,
            exact_effect_execution_demand: None,
            exact_effect_selection: None,
            damage_state: prepared.damage_state,
            candidate_scene_key: prepared.candidate_scene_key,
            effect_execution_demand: None,
            selected_effect_count: None,
            effect_selection: None,
            trace: FrameDamageTraceState {
                initial_repaint: initial_repaint_trace,
                ..trace
            },
        }))
    }

    pub(super) fn plan_effect_demand(
        &mut self,
        request: &EglSceneDrawRequest<'_>,
        planned: &mut PlannedFrame,
    ) {
        let width = self.scene.current_size.0;
        let height = self.scene.current_size.1;
        let compiled_graph = match planned.execution_plan.as_ref() {
            FrameExecutionPlan::EffectGraph(graph) => Some(graph),
            FrameExecutionPlan::LegacyScene => None,
        };
        let demand_trace_seed = self
            .effects
            .effect_trace
            .enabled()
            .then(|| {
                compiled_graph.map(|graph| effect_demand_plan_begin_seed(&planned.plan, graph))
            })
            .flatten();
        if self.effects.effect_trace.enabled() {
            let mut demand_trace_begin_summary = telemetry::effect_trace_summary(
                self.scene,
                request.effects,
                Some(&planned.plan),
                compiled_graph,
                None,
            );
            demand_trace_begin_summary.demand_plan = demand_trace_seed;
            self.effects.effect_trace.frame_boundary(
                "effect_demand_plan",
                "begin",
                demand_trace_begin_summary,
            );
        }
        let demand = match planned.execution_plan.as_ref() {
            FrameExecutionPlan::LegacyScene => None,
            FrameExecutionPlan::EffectGraph(graph) => {
                Some(if self.effects.effect_trace.enabled() {
                    let (demand, snapshot) =
                        resolve_effect_execution_for_repaint_plan_with_diagnostics(
                            &self.scene.repaint_planner,
                            graph,
                            &mut planned.plan,
                            width,
                            height,
                        );
                    self.effects
                        .effect_trace
                        .effect_execution_resolution(|| snapshot);
                    demand
                } else {
                    resolve_effect_execution_for_repaint_plan(
                        &self.scene.repaint_planner,
                        graph,
                        &mut planned.plan,
                        width,
                        height,
                    )
                })
            }
        };
        let exact_demand = match planned.exact_execution_plan.as_deref() {
            Some(FrameExecutionPlan::EffectGraph(graph)) => {
                let mut exact_repaint_plan = planned.plan.clone();
                Some(resolve_effect_execution_for_repaint_plan(
                    &self.scene.repaint_planner,
                    graph,
                    &mut exact_repaint_plan,
                    width,
                    height,
                ))
            }
            _ => None,
        };
        let selected_effect_count = demand.as_ref().map(|demand| demand.instances.len());
        let demand_trace_stats = self
            .effects
            .effect_trace
            .enabled()
            .then(|| demand.as_ref().map(EffectExecutionDemand::plan_stats))
            .flatten();
        if self.effects.effect_trace.enabled() {
            let mut demand_trace_end_summary = telemetry::effect_trace_summary(
                self.scene,
                request.effects,
                Some(&planned.plan),
                compiled_graph,
                selected_effect_count,
            );
            demand_trace_end_summary.demand_plan = demand_trace_stats;
            self.effects.effect_trace.frame_boundary(
                "effect_demand_plan",
                "end",
                demand_trace_end_summary,
            );
        }
        self.effects.effect_trace.effect_repaint_provenance(|| {
            EffectRepaintProvenanceSnapshot::new(
                planned
                    .trace
                    .input
                    .expect("enabled effect trace must capture input damage"),
                planned
                    .trace
                    .scene
                    .expect("enabled effect trace must capture scene damage"),
                planned
                    .trace
                    .merged
                    .expect("enabled effect trace must capture merged damage"),
                planned
                    .trace
                    .initial_repaint
                    .expect("enabled effect trace must capture initial repaint"),
                RepaintPlanTraceSnapshot::from_plan(&planned.plan, width, height),
                planned
                    .trace
                    .complexity_shadow
                    .expect("enabled effect trace must capture damage complexity shadow"),
            )
        });
        if let Some(demand) = &demand {
            self.scene.frame_stats.effect_instances_pruned = self
                .scene
                .frame_stats
                .effect_instances_visible
                .saturating_sub(demand.instances.len());
        }
        planned.effect_execution_demand = demand;
        planned.exact_effect_execution_demand = exact_demand;
        planned.selected_effect_count = selected_effect_count;
    }

    pub(super) fn plan_consumers(
        &mut self,
        request: &EglSceneDrawRequest<'_>,
        planned: &mut PlannedFrame,
    ) -> SurfaceConsumerPlan {
        self.scene.ensure_capture_command_metadata();
        let (width, height) = self.scene.current_size;
        let repair_rects = super::super::repaint_plan_output_rects(&planned.plan, width, height);
        let execution_mode = scene_execution_mode();
        let cache_hit = if execution_mode == SceneExecutionMode::Legacy {
            self.scene.scene_region_cache.invalidate();
            self.scene.scene_region_plan.clear_for_legacy();
            self.scene.frame_stats.base_region_legacy_mode_frames = 1;
            false
        } else {
            self.scene.scene_region_cache.prepare(
                &mut self.scene.scene_region_plan,
                &self.scene.commands,
                &repair_rects,
                self.scene.scene_command_topology_generation,
                super::super::geometry::scene_region_cache_enabled(),
            )
        };
        let region_plan = &self.scene.scene_region_plan;
        self.scene.frame_stats.base_region_plan_builds =
            usize::from(execution_mode != SceneExecutionMode::Legacy && !cache_hit);
        self.scene.frame_stats.base_region_cache_hits = usize::from(cache_hit);
        self.scene.frame_stats.base_region_cache_saved_pairs = if cache_hit {
            region_plan.stats.command_repair_tests
        } else {
            region_plan.incremental_saved_pairs
        };
        self.scene
            .frame_stats
            .base_region_incremental_reused_repairs = if cache_hit {
            0
        } else {
            region_plan.incremental_reused_repairs
        };
        self.scene.frame_stats.base_region_spatial_queries = if cache_hit {
            0
        } else {
            region_plan.spatial_queries
        };
        self.scene.frame_stats.base_region_spatial_index_builds = if cache_hit {
            0
        } else {
            region_plan.spatial_index_builds
        };
        self.scene.frame_stats.base_region_spatial_skipped_commands = if cache_hit {
            0
        } else {
            region_plan.spatial_skipped_commands
        };
        self.scene.frame_stats.base_region_spatial_skipped_pairs = if cache_hit {
            0
        } else {
            region_plan.spatial_skipped_pairs
        };
        self.scene.frame_stats.base_region_input_rects = region_plan.stats.input_rects;
        self.scene.frame_stats.base_region_normalized_rects = region_plan.stats.normalized_rects;
        self.scene.frame_stats.base_region_commands_visited = if cache_hit {
            0
        } else {
            region_plan
                .stats
                .outer_commands_visited
                .saturating_sub(region_plan.spatial_skipped_commands)
        };
        self.scene.frame_stats.base_region_command_repair_tests = if cache_hit {
            0
        } else {
            region_plan
                .stats
                .command_repair_tests
                .saturating_sub(region_plan.incremental_saved_pairs)
                .saturating_sub(region_plan.spatial_skipped_pairs)
        };
        self.scene.frame_stats.base_region_planned_commands = region_plan.stats.planned_commands;
        self.scene.frame_stats.base_region_clip_pieces = region_plan.stats.clip_pieces;
        self.scene
            .frame_stats
            .base_region_occlusion_overflow_fallbacks =
            region_plan.stats.occlusion_overflow_fallbacks;
        self.scene.frame_stats.base_region_legacy_fallbacks = usize::from(
            execution_mode != SceneExecutionMode::Legacy && region_plan.fallback.is_some(),
        );
        self.scene.frame_stats.legacy_scene_scan_pairs_baseline =
            self.scene.commands.len().saturating_mul(repair_rects.len());
        let mut consumer_plan =
            region_plan.surface_consumers_or_legacy(&self.scene.commands, &repair_rects);
        self.lifecycle
            .extend_surface_consumers(&mut consumer_plan, &repair_rects);
        add_surface_consumers_for_command_range(
            &mut consumer_plan,
            &self.scene.cursor_commands,
            0,
            self.scene.cursor_commands.len(),
            &repair_rects,
        );
        let effect_selection = match (
            planned.execution_plan.as_ref(),
            &planned.effect_execution_demand,
        ) {
            (FrameExecutionPlan::EffectGraph(graph), Some(demand)) => {
                let mut selection = super::super::effects::select_effect_execution(graph, demand);
                // Consumers of a shared backdrop sample it, so they are
                // retained candidates only while it is the cached texture of
                // the previous frame (their pre-composite pixels are then
                // unchanged too).
                let shared_backdrop_unchanged =
                    planned.precomputed_backdrop.as_ref().is_some_and(|plan| {
                        super::execute::stored_precomputed_backdrop_current(
                            self.scene,
                            &self.effects.effect_resources,
                            plan,
                        )
                    });
                super::super::effects::plan_retained_effect_outputs(
                    self.scene,
                    self.effects,
                    graph,
                    demand,
                    &mut selection,
                    shared_backdrop_unchanged,
                );
                debug_assert_eq!(
                    self.scene.capture_metadata_generation,
                    self.scene.scene_command_topology_generation,
                    "capture metadata must track the authoritative scene command generation"
                );
                consumer_plan.extend(
                    &super::super::effects::plan_effect_surface_consumers_with_metadata(
                        graph,
                        demand,
                        &selection,
                        &self.scene.commands,
                        &self.scene.capture_layers,
                        &self.scene.capture_visual_groups,
                        &repair_rects,
                        (width, height),
                        *super::super::effects::effect_debug_config(),
                    ),
                );
                Some(selection)
            }
            _ => None,
        };
        let exact_effect_selection = match (
            planned.exact_execution_plan.as_deref(),
            &planned.exact_effect_execution_demand,
        ) {
            (Some(FrameExecutionPlan::EffectGraph(graph)), Some(demand)) => {
                let selection = super::super::effects::select_effect_execution(graph, demand);
                consumer_plan.extend(
                    &super::super::effects::plan_effect_surface_consumers_with_metadata(
                        graph,
                        demand,
                        &selection,
                        &self.scene.commands,
                        &self.scene.capture_layers,
                        &self.scene.capture_visual_groups,
                        &repair_rects,
                        (width, height),
                        *super::super::effects::effect_debug_config(),
                    ),
                );
                Some(selection)
            }
            _ => None,
        };
        let precomputed_backdrop_demanded =
            planned
                .precomputed_backdrop
                .as_ref()
                .is_some_and(|precomputed| {
                    precomputed.consumers.iter().any(|consumer| {
                        effect_selection.as_ref().is_some_and(|selection| {
                            selection.executed_instances.contains(&consumer.instance)
                        })
                    })
                });
        if precomputed_backdrop_demanded && let Some(precomputed) = &planned.precomputed_backdrop {
            let (draw_end, _) = super::super::effects::composition_range_with_metadata(
                &self.scene.commands,
                &self.scene.capture_layers,
                &self.scene.capture_visual_groups,
                precomputed.baseline_anchor,
                precomputed.baseline_visual_group,
                precomputed.baseline_anchor_scope,
            );
            let full_output = [super::super::OutputRect::new(0, 0, width, height)];
            add_surface_consumers_for_command_range(
                &mut consumer_plan,
                &self.scene.commands,
                0,
                draw_end,
                &full_output,
            );
        }
        consumer_plan.finish();
        self.scene.frame_stats.surface_resource_candidates = request.surfaces.len();
        self.scene.frame_stats.surface_resource_consumers = consumer_plan
            .surface_ids()
            .iter()
            .filter(|surface_id| {
                request
                    .surfaces
                    .iter()
                    .any(|surface| surface.surface_id == **surface_id)
            })
            .count();
        self.scene.frame_stats.surface_resource_deferred = self
            .scene
            .frame_stats
            .surface_resource_candidates
            .saturating_sub(self.scene.frame_stats.surface_resource_consumers);
        planned.effect_selection = effect_selection;
        planned.exact_effect_selection = exact_effect_selection;
        consumer_plan
    }

    pub(super) fn realize_consumers(
        &mut self,
        egl: &super::super::EglInstance,
        egl_display: egl::Display,
        request: &EglSceneDrawRequest<'_>,
        _planned: &PlannedFrame,
        consumer_plan: &SurfaceConsumerPlan,
    ) -> RendererResult<()> {
        // External YUV was qualified at native sample centers. Scaled replay
        // targets may interpolate YUV before clamping, unlike RGB sampling.
        // Keep both the optimized and exact fallback graph on the RGB path
        // when any scene/surface capture has a different physical extent.
        let native_capture_sampling = |plan: &FrameExecutionPlan| match plan {
            FrameExecutionPlan::LegacyScene => true,
            FrameExecutionPlan::EffectGraph(graph) => graph
                .passes
                .iter()
                .filter(|p| {
                    matches!(
                        p.kind,
                        oblivion_one::effects::RenderPassKind::SceneCapture
                            | oblivion_one::effects::RenderPassKind::SurfaceCapture
                    )
                })
                .all(|p| {
                    p.output
                        .and_then(|id| graph.textures.iter().find(|t| t.id == id))
                        .is_some_and(|t| t.width == t.domain.width && t.height == t.domain.height)
                }),
        };
        // Evaluated lazily by the resource loop, only for an eligible YUV
        // consumer. No second surface traversal or RGB effect-graph scan.
        let allow_external = || {
            !self.effects.capture_in_progress
                && request.output_scale == 1.0
                && request.window_preview.is_none()
                && request.resize_morphs.is_empty()
                && request.lifecycle.samples.is_empty()
                && request.lifecycle_surfaces.is_empty()
                && request.lifecycle_marker_insertions.is_empty()
                && !self.lifecycle.has_active_samples()
                && native_capture_sampling(_planned.execution_plan.as_ref())
                && _planned
                    .exact_execution_plan
                    .as_deref()
                    .is_none_or(native_capture_sampling)
        };
        // A full-output visibility proof is necessary here: an untouched
        // visible surface is absent from a partial-repaint consumer plan.
        // Never sweep while effects, previews, or retained lifecycle visuals
        // can consume pixels outside the final ordinary scene.
        if !self.effects.capture_in_progress
            && request.window_preview.is_none()
            && request.capture_cursor.is_none()
            && request.effects.instances.is_empty()
            && request.lifecycle.samples.is_empty()
            && request.lifecycle_surfaces.is_empty()
            && request.lifecycle_marker_insertions.is_empty()
            && request.external_overlay_surface_ids.is_empty()
            && request.wallpaper_echo.is_none()
            && !request.special_workspace_dim.is_active()
            && !self.lifecycle.has_active_samples()
            && let Some(budget) = self.resources.cold_surface_sweep_budget()
        {
            let full = [super::super::OutputRect::new(
                0,
                0,
                request.width,
                request.height,
            )];
            let visible =
                super::super::geometry::plan_surface_consumers(&self.scene.commands, &full);
            self.resources.evict_cold_uploaded_surfaces(
                self.gl,
                egl,
                egl_display,
                budget,
                &visible,
                consumer_plan,
                request.surfaces,
            );
        }
        let mut telemetry = ResourceTelemetry::new(&mut self.scene.frame_stats);
        self.resources.realize_surface_resources_for_consumers(
            self.gl,
            egl,
            egl_display,
            SurfaceResourceInputs {
                canonical: request.surfaces,
                lifecycle: request.lifecycle_surfaces,
                client_cursor: request.client_cursor.map(|cursor| cursor.surface),
            },
            consumer_plan,
            allow_external,
            &request.surface_resource_sync_states,
            &mut telemetry,
        )?;
        if !self.effects.capture_in_progress
            && request.window_preview.is_none()
            && request.lifecycle.samples.is_empty()
            && request.lifecycle_surfaces.is_empty()
            && !self.lifecycle.has_active_samples()
        {
            self.resources
                .sweep_warm_dmabuf_views(self.gl, egl, egl_display, &mut telemetry);
        }
        Ok(())
    }
}

pub(in crate::egl_renderer) fn split_external_overlay_surfaces(
    surfaces: &[RenderableSurface],
    external_overlay_surface_ids: &[u32],
) -> (Vec<RenderableSurface>, Vec<RenderableSurface>) {
    if external_overlay_surface_ids.is_empty() {
        return (Vec::new(), Vec::new());
    }
    surfaces
        .iter()
        .cloned()
        .partition(|surface| !external_overlay_surface_ids.contains(&surface.surface_id))
}

pub(in crate::egl_renderer) fn resolve_scene_damage_authority(
    scene_changed: bool,
    damage_authority_available: bool,
    output_damage: OutputDamage,
) -> (OutputDamage, bool) {
    if scene_changed && !damage_authority_available && output_damage == OutputDamage::Empty {
        (OutputDamage::Full, true)
    } else {
        (output_damage, false)
    }
}

/// Where each surface's content may differ from the last presented frame,
/// in output pixels, from the same per-surface damage that builds the
/// frame's damage authority.
fn surface_output_damage(
    surfaces: &[compositor::RenderableSurface],
    output_scale: f64,
    width: u32,
    height: u32,
) -> rustc_hash::FxHashMap<u32, oblivion_one::effects::EffectRegion> {
    use oblivion_one::compositor::{RenderSceneElementId, RenderableSurfaceDamage};
    use oblivion_one::effects::{EffectRect, EffectRegion};
    let output = EffectRect::new(0, 0, width, height);
    let to_rect = |target: compositor::SurfaceTargetRect| {
        EffectRect::new(target.x(), target.y(), target.width(), target.height())
            .and_then(|rect| output.and_then(|output| rect.intersect(output)))
    };
    compositor::render_scene_elements_for_surfaces(surfaces, output_scale)
        .iter()
        .map(|element| {
            let RenderSceneElementId::Surface(surface_id) = element.id();
            let mut region = EffectRegion::empty();
            match element.damage() {
                RenderableSurfaceDamage::Empty => {}
                RenderableSurfaceDamage::Full | RenderableSurfaceDamage::HistoryLost => {
                    region.extend_rects(to_rect(element.visible_target()));
                }
                RenderableSurfaceDamage::Partial(_) => {
                    let buffer_size = element.buffer_size();
                    for rect in element
                        .damage()
                        .clipped_rects(buffer_size.width, buffer_size.height)
                    {
                        region.extend_rects(
                            element
                                .output_damage_targets_for_buffer_rect(rect)
                                .into_iter()
                                .filter_map(to_rect),
                        );
                    }
                }
            }
            (surface_id, region)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_presentation_begin_seed_does_not_claim_caller_conservative_demand() {
        let graph = oblivion_one::effects::CompiledFrameGraph {
            passes: Vec::new(),
            textures: Vec::new(),
            instances: Vec::new(),
            final_damage: oblivion_one::effects::EffectRegion::empty(),
            stats: Default::default(),
        };
        let plan = RepaintPlan {
            render_damage: OutputDamage::Full,
            repair_damage: OutputDamage::Full,
            mode: RepaintMode::Full,
            fallback_reason: None,
            ..RepaintPlan::default()
        };

        let seed = effect_demand_plan_begin_seed(&plan, &graph);

        assert!(!seed.conservative_full);
    }

    #[test]
    fn surface_command_diagnostic_identity_stays_frozen_after_live_surface_changes() {
        let mut surface = crate::egl_renderer::tests::lifecycle_shm_surface(
            oblivion_one::compositor::RenderableSurfaceDamage::Empty,
        );
        let frozen = surface_draw_diagnostic_identity(&surface);
        assert_eq!(frozen.buffer_source, SurfaceBufferSourceDiagnostic::Shm);

        surface.generation = surface.generation.saturating_add(1);
        surface.commit_sequence = oblivion_one::compositor::SurfaceCommitSequence(88);
        let mut buffer_ids = oblivion_one::render_backend::buffer::BufferIdAllocator::default();
        let _first_id = buffer_ids.allocate().expect("first test buffer ID");
        let replacement_id = buffer_ids.allocate().expect("replacement test buffer ID");
        surface.buffer = oblivion_one::render_backend::buffer::CommittedSurfaceBuffer::shm_snapshot(
            replacement_id,
            oblivion_one::render_backend::buffer::BufferSize::new(2, 2).expect("test surface size"),
            vec![0xff00_0000; 4],
        );

        assert_eq!(frozen.surface_id, 7);
        assert_eq!(frozen.generation, 2);
        assert_eq!(frozen.commit_sequence, 0);
        assert_eq!(frozen.buffer_id, 1);
        assert_ne!(surface.generation, frozen.generation);
        assert_ne!(surface.commit_sequence.get(), frozen.commit_sequence);
        assert_ne!(surface.buffer_id().get(), frozen.buffer_id);
    }
}

/// One stderr line per traced frame (`astreactl effects retained trace=N`):
/// every surface's placement and content extent, the effect instances and
/// the presentation opacity/clip overrides, so a frame missing a window can
/// be traced to the scene it was given.
fn trace_scene_frame(request: &EglSceneDrawRequest<'_>) {
    use std::fmt::Write as _;
    let mono_ns = {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: valid out pointer for clock_gettime.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
    };
    let mut line = format!(
        "scene-trace t={mono_ns} frame={:?} damage={} surfaces=",
        request.frame_id,
        match &request.current_damage {
            None => "none".to_string(),
            Some(damage) => format!("{damage:?}"),
        }
    );
    for surface in request.surfaces {
        let _ = write!(
            line,
            "[{}@{},{} {}x{}",
            surface.surface_id, surface.x, surface.y, surface.width, surface.height
        );
        if let Some(target) = surface.render_target_size {
            let _ = write!(line, " tgt={}x{}", target.width, target.height);
        }
        if let Some(uv) = surface.content_uv_extent {
            let _ = write!(line, " uv={:.3}x{:.3}", uv.width, uv.height);
        }
        if let Some(clip) = &surface.visual_clip {
            let _ = write!(line, " clip={clip:?}");
        }
        let _ = write!(
            line,
            " g{} b{}]",
            surface.generation,
            surface.buffer.buffer_id().get()
        );
    }
    line.push_str(" effects=");
    for instance in &request.effects.instances {
        let _ = write!(
            line,
            "[{} {:?} {:?} stable={}]",
            instance.id.get(),
            instance.anchor,
            instance.region.bounding_rect(),
            instance.stable_backdrop_signature.is_some()
        );
    }
    for opacity in request.presentation_opacities {
        let _ = write!(
            line,
            " opacity={}:{:?}",
            opacity.root_surface_id, opacity.opacity
        );
    }
    for clip in request.presentation_clips {
        let _ = write!(line, " clip={}:{:?}", clip.root_surface_id, clip.clip);
    }
    eprintln!("{line}");
}
