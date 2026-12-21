use rustc_hash::FxHashMap as HashMap;

use glow::HasContext;
use oblivion_one::effects::{
    CompiledFrameGraph, CompiledPrecomputedBackdropPlan, GraphTextureId, RenderPassKind,
    compile_precomputed_backdrop_build,
};

use super::super::checkpoint::CheckpointEffectCausalState;
use super::super::{
    EffectExecutionContext, EffectFailureReason, LifecycleRenderContext, RendererResult,
    damage::{OutputRect, RenderExecution, RepaintPlan},
    effects::{
        EffectDebugConfig, EffectExecutionSelection, EffectExecutionStats, EffectTextureFilter,
        EffectTextureFormat, EffectTextureKey, GraphTextureBinding, PooledEffectTexture,
        PrecomputedBackdropCacheKey, SceneReplayWorkMode, composition_range_with_metadata,
    },
    scene_state::{SceneRenderState, SceneTextureSources},
};
use super::{
    pipeline::FramePipeline,
    planning::PlannedFrame,
    telemetry,
    types::{EglFrameOutcome, EglSceneDrawRequest, EglSceneFrameCommit},
};

#[derive(Default)]
struct PrecomputedWindowBlurFrameTelemetry {
    consumers: usize,
    built: bool,
    cache_hit: bool,
    fallback: bool,
    fallback_reason: &'static str,
    build_stats: Option<EffectExecutionStats>,
}

struct PrecomputedBackdropPreparation {
    texture: PooledEffectTexture,
    stats: EffectExecutionStats,
    cache_key: Option<PrecomputedBackdropCacheKey>,
    cache_hit: bool,
}

impl FramePipeline<'_> {
    pub(super) fn execute_frame(
        &mut self,
        request: &EglSceneDrawRequest<'_>,
        planned: &PlannedFrame,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
    ) -> RendererResult<()> {
        let compiled_graph = match planned.execution_plan.as_ref() {
            oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) => Some(graph),
            oblivion_one::effects::FrameExecutionPlan::LegacyScene => None,
        };
        if self.effects.effect_trace.enabled() {
            self.effects.effect_trace.frame_boundary(
                "renderer_draw_complete",
                "begin",
                telemetry::effect_trace_summary(
                    self.scene,
                    request.effects,
                    Some(&planned.plan),
                    compiled_graph,
                    planned.selected_effect_count,
                ),
            );
        }
        let mut precomputed_telemetry = PrecomputedWindowBlurFrameTelemetry {
            fallback_reason: "none",
            ..PrecomputedWindowBlurFrameTelemetry::default()
        };
        let baseline_result = if self.lifecycle.has_active_samples() {
            self.execute_lifecycle_free_baseline(planned, framebuffer_origin)
        } else {
            Ok(())
        };
        let draw_result = baseline_result.and_then(|()| match planned.execution_plan.as_ref() {
            oblivion_one::effects::FrameExecutionPlan::LegacyScene => {
                self.draw_textured_layers(&planned.plan, framebuffer_origin, true, true)
            }
            oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) => {
                let demand = planned
                    .effect_execution_demand
                    .as_ref()
                    .expect("effect graph execution must have an execution demand");
                let selection = planned
                    .effect_selection
                    .as_ref()
                    .expect("effect graph execution must have an execution selection");
                let selected_precomputed_consumers = planned
                    .precomputed_backdrop
                    .as_ref()
                    .map(|precomputed| {
                        precomputed
                            .consumers
                            .iter()
                            .filter(|consumer| {
                                selection.executed_instances.contains(&consumer.instance)
                            })
                            .count()
                    })
                    .unwrap_or(0);
                precomputed_telemetry.consumers = selected_precomputed_consumers;
                let execution_result = if selected_precomputed_consumers == 0 {
                    self.execute_effect_graph_with_overlays(
                        graph,
                        framebuffer_origin,
                        &planned.plan,
                        demand,
                        selection,
                    )
                } else {
                    let precomputed = planned
                        .precomputed_backdrop
                        .as_ref()
                        .expect("selected optimized consumers require a shared plan");
                    let preparation = self
                        .prepare_precomputed_backdrop(precomputed, framebuffer_origin)
                        .map_err(|_| ());
                    dispatch_shared_preparation(preparation, |outcome| match outcome {
                        SharedPreparationOutcome::Ready(PrecomputedBackdropPreparation {
                            texture: shared_texture,
                            stats: build_stats,
                            cache_key,
                            cache_hit,
                        }) => {
                            precomputed_telemetry.built = !cache_hit;
                            precomputed_telemetry.cache_hit = cache_hit;
                            precomputed_telemetry.build_stats = Some(build_stats);
                            if self
                                .effects
                                .effect_resources
                                .prepare_graph(self.gl, graph)
                                .is_err()
                            {
                                precomputed_telemetry.fallback = true;
                                precomputed_telemetry.fallback_reason =
                                    "optimized_preflight_failed";
                                let release = self.effects.effect_resources.release(shared_texture);
                                if let Err(error) = release {
                                    return Err(error.into());
                                }
                                let exact_graph = match planned.exact_execution_plan.as_deref() {
                                    Some(
                                        oblivion_one::effects::FrameExecutionPlan::EffectGraph(
                                            graph,
                                        ),
                                    ) => graph,
                                    _ => {
                                        return Err(std::io::Error::other(
                                            "precomputed fallback has no exact graph",
                                        )
                                        .into());
                                    }
                                };
                                // The retained plan skipped passes of the
                                // optimized graph only.
                                self.effects.retained_output_plan = None;
                                let exact_demand = planned
                                    .exact_effect_execution_demand
                                    .as_ref()
                                    .expect("precomputed fallback requires exact demand");
                                let exact_selection = planned
                                    .exact_effect_selection
                                    .as_ref()
                                    .expect("precomputed fallback requires exact selection");
                                self.execute_effect_graph_with_overlays(
                                    exact_graph,
                                    framebuffer_origin,
                                    &planned.plan,
                                    exact_demand,
                                    exact_selection,
                                )
                            } else {
                                let optimized = self
                                    .execute_effect_graph_with_precomputed_backdrop(
                                        graph,
                                        precomputed,
                                        &shared_texture,
                                        framebuffer_origin,
                                        &planned.plan,
                                        demand,
                                        selection,
                                    );
                                match (optimized, cache_key) {
                                    (Ok(stats), Some(key)) => {
                                        self.effects
                                            .effect_resources
                                            .store_precomputed_backdrop(key, shared_texture);
                                        Ok(stats)
                                    }
                                    (optimized, _) => {
                                        let release =
                                            self.effects.effect_resources.release(shared_texture);
                                        match (optimized, release) {
                                            (Ok(stats), Ok(())) => Ok(stats),
                                            (Err(error), _) => Err(error),
                                            (Ok(_), Err(error)) => Err(error.into()),
                                        }
                                    }
                                }
                            }
                        }
                        SharedPreparationOutcome::Failed => {
                            precomputed_telemetry.fallback = true;
                            precomputed_telemetry.fallback_reason = "shared_prepare_failed";
                            let exact_graph = match planned.exact_execution_plan.as_deref() {
                                Some(oblivion_one::effects::FrameExecutionPlan::EffectGraph(
                                    graph,
                                )) => graph,
                                _ => {
                                    return Err(std::io::Error::other(
                                        "precomputed fallback has no exact graph",
                                    )
                                    .into());
                                }
                            };
                            self.effects.retained_output_plan = None;
                            let exact_demand = planned
                                .exact_effect_execution_demand
                                .as_ref()
                                .expect("precomputed fallback requires exact demand");
                            let exact_selection = planned
                                .exact_effect_selection
                                .as_ref()
                                .expect("precomputed fallback requires exact selection");
                            self.execute_effect_graph_with_overlays(
                                exact_graph,
                                framebuffer_origin,
                                &planned.plan,
                                exact_demand,
                                exact_selection,
                            )
                        }
                    })
                };
                if selected_precomputed_consumers > 0 {
                    super::super::effects::record_shared_backdrop(
                        precomputed_telemetry.built,
                        precomputed_telemetry.cache_hit,
                        precomputed_telemetry.fallback,
                    );
                }
                self.emit_precomputed_window_blur_telemetry(planned, &precomputed_telemetry);
                match execution_result {
                    Ok(execution_stats) => {
                        self.scene.frame_stats.effect_instances_executed =
                            execution_stats.instances;
                        self.scene.frame_stats.effect_passes_executed = execution_stats.passes;
                        self.scene.frame_stats.effect_cost_scope_identity =
                            execution_stats.cost_scope_identity;
                        self.scene.frame_stats.effect_cost_eligible_passes =
                            execution_stats.cost_eligible_passes;
                        self.scene.frame_stats.effect_cost_predicted_passes =
                            execution_stats.cost_predicted_passes;
                        self.scene.frame_stats.effect_cost_predicted_ns =
                            execution_stats.cost_predicted_ns;
                        self.scene.frame_stats.scene_replay_work_overflow_fallbacks =
                            execution_stats.scene_replay_work_overflow_fallbacks;
                        self.scene.frame_stats.blur_downsample_passes =
                            execution_stats.blur_downsamples;
                        self.scene.frame_stats.blur_upsample_passes =
                            execution_stats.blur_upsamples;
                        self.scene.frame_stats.effect_capture_pixels_executed =
                            execution_stats.capture_execution_pixels;
                        self.scene.frame_stats.effect_resource_acquisitions =
                            execution_stats.resource_acquisitions;
                        if let Some(build_stats) = &precomputed_telemetry.build_stats {
                            self.scene.frame_stats.effect_passes_executed = self
                                .scene
                                .frame_stats
                                .effect_passes_executed
                                .saturating_add(build_stats.passes);
                            self.scene.frame_stats.blur_downsample_passes = self
                                .scene
                                .frame_stats
                                .blur_downsample_passes
                                .saturating_add(build_stats.blur_downsamples);
                            self.scene.frame_stats.blur_upsample_passes = self
                                .scene
                                .frame_stats
                                .blur_upsample_passes
                                .saturating_add(build_stats.blur_upsamples);
                            self.scene.frame_stats.effect_capture_pixels_executed = self
                                .scene
                                .frame_stats
                                .effect_capture_pixels_executed
                                .saturating_add(build_stats.capture_execution_pixels);
                            self.scene.frame_stats.effect_resource_acquisitions = self
                                .scene
                                .frame_stats
                                .effect_resource_acquisitions
                                .saturating_add(build_stats.resource_acquisitions);
                        }
                        Ok(())
                    }
                    Err(error) => {
                        self.effects
                            .effect_resources
                            .invalidate_checkpoint_capture_contents();
                        self.scene.frame_stats.effect_fallbacks =
                            self.scene.frame_stats.effect_fallbacks.saturating_add(1);
                        self.scene.frame_stats.effect_instances_failed =
                            self.scene.frame_stats.effect_instances_visible;
                        self.scene.frame_stats.effect_failure_reason =
                            Some(EffectFailureReason::from_error(error.as_ref()));
                        if self.scene.frame_stats.effect_failure_reason
                            == Some(EffectFailureReason::ShaderUnavailable)
                        {
                            self.effects.failed_effect_generation =
                                Some(self.effects.effect_registry_generation);
                        }
                        self.draw_textured_layers(&planned.plan, framebuffer_origin, true, true)
                    }
                }
            }
        });
        if matches!(
            planned.execution_plan.as_ref(),
            oblivion_one::effects::FrameExecutionPlan::LegacyScene
        ) {
            self.emit_precomputed_window_blur_telemetry(planned, &precomputed_telemetry);
        }
        if let Err(error) = draw_result {
            if self.effects.effect_trace.enabled() {
                self.effects.effect_trace.frame_boundary(
                    "renderer_draw_complete",
                    "end",
                    telemetry::effect_trace_summary(
                        self.scene,
                        request.effects,
                        Some(&planned.plan),
                        compiled_graph,
                        planned.selected_effect_count,
                    ),
                );
            }
            self.scene.repaint_planner.invalidate();
            return Err(error);
        }
        if self.effects.effect_trace.enabled() {
            self.effects.effect_trace.frame_boundary(
                "renderer_draw_complete",
                "end",
                telemetry::effect_trace_summary(
                    self.scene,
                    request.effects,
                    Some(&planned.plan),
                    compiled_graph,
                    planned.selected_effect_count,
                ),
            );
        }
        Ok(())
    }

    pub(super) fn settle_frame(
        &mut self,
        planned: PlannedFrame,
        primary_coverage: super::super::primary_coverage::PrimaryCoverage,
    ) -> EglFrameOutcome {
        self.lifecycle.record_missing_evidence_fallbacks(
            f64::from(self.effects.effect_output_scale),
            self.scene.current_size,
        );
        let frame_survived = !self.lifecycle.has_fallbacks();
        self.lifecycle.trace_frame_events(frame_survived);
        if self.lifecycle.has_fallbacks() {
            self.scene.repaint_planner.invalidate();
            return EglFrameOutcome::LifecycleFallback {
                stats: self.scene.frame_stats,
                fallbacks: self.lifecycle.fallbacks(),
            };
        }
        telemetry::record_effect_resource_metrics(self.scene, self.effects);
        telemetry::record_repaint_stats(self.scene, &planned.plan);
        EglFrameOutcome::Rendered {
            commit: EglSceneFrameCommit {
                primary_coverage,
                #[cfg(feature = "wallpaper-runtime")]
                wallpaper_revision: None,
                #[cfg(feature = "wallpaper-runtime")]
                wallpaper_damage: self.wallpaper_damage.take(),
                repaint_plan: planned.plan,
                damage_state: planned.damage_state,
                scene_key: planned.candidate_scene_key,
            },
            stats: self.scene.frame_stats,
            lifecycle_evidence: self.lifecycle.evidence(),
        }
    }

    fn execute_lifecycle_free_baseline(
        &mut self,
        planned: &PlannedFrame,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
    ) -> RendererResult<()> {
        match planned.execution_plan.as_ref() {
            oblivion_one::effects::FrameExecutionPlan::LegacyScene => {
                self.draw_textured_layers(&planned.plan, framebuffer_origin, false, false)?;
            }
            oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) => {
                let demand = planned
                    .effect_execution_demand
                    .as_ref()
                    .expect("effect graph execution must have an execution demand");
                let selection = planned
                    .effect_selection
                    .as_ref()
                    .expect("effect graph execution must have an execution selection");
                let optimized_consumer_selected = planned
                    .precomputed_backdrop
                    .as_ref()
                    .is_some_and(|precomputed| {
                        precomputed.consumers.iter().any(|consumer| {
                            selection.executed_instances.contains(&consumer.instance)
                        })
                    });
                let baseline_result = if optimized_consumer_selected {
                    let exact_graph = match planned.exact_execution_plan.as_deref() {
                        Some(oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph)) => {
                            graph
                        }
                        _ => {
                            return Err(std::io::Error::other(
                                "optimized lifecycle baseline has no exact effect graph",
                            )
                            .into());
                        }
                    };
                    let exact_demand = planned
                        .exact_effect_execution_demand
                        .as_ref()
                        .expect("optimized lifecycle baseline requires exact demand");
                    let exact_selection = planned
                        .exact_effect_selection
                        .as_ref()
                        .expect("optimized lifecycle baseline requires exact selection");
                    self.execute_effect_graph_lifecycle_free(
                        exact_graph,
                        framebuffer_origin,
                        &planned.plan,
                        exact_demand,
                        exact_selection,
                    )
                } else {
                    self.execute_effect_graph_lifecycle_free(
                        graph,
                        framebuffer_origin,
                        &planned.plan,
                        demand,
                        selection,
                    )
                };
                if baseline_result.is_err() {
                    // The normal effect path owns effect failure reporting and
                    // will use its existing legacy fallback if needed. Seed
                    // retained source capture with the same canonical-only
                    // fallback scene in the meantime.
                    self.effects
                        .effect_resources
                        .invalidate_checkpoint_capture_contents();
                    self.draw_textured_layers(&planned.plan, framebuffer_origin, false, false)?;
                }
            }
        }
        self.prepare_lifecycle_visual_sources(&planned.plan, framebuffer_origin)
    }

    fn execute_effect_graph_lifecycle_free(
        &mut self,
        graph: &CompiledFrameGraph,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
        repaint_plan: &RepaintPlan,
        demand: &oblivion_one::effects::EffectExecutionDemand,
        selection: &EffectExecutionSelection,
    ) -> RendererResult<()> {
        let mut prepared = {
            let mut context = self.effect_execution_context_with_lifecycle_replay(false);
            super::super::effects::prepare_effect_graph_execution_with_external_bindings(
                &mut context,
                graph,
                framebuffer_origin,
                repaint_plan,
                demand,
                selection,
                *super::super::effects::effect_debug_config(),
                None,
                HashMap::default(),
            )?
        };
        let composition_target = prepared.composition_target();
        let result = {
            let mut context = self.effect_execution_context_with_lifecycle_replay(false);
            super::super::effects::execute_prepared_effect_graph_core(&mut context, &mut prepared)
        };
        let result = {
            let mut context = self.effect_execution_context_with_lifecycle_replay(false);
            super::super::effects::finish_prepared_effect_graph_execution(
                &mut context,
                prepared,
                result,
            )
        };
        if result.is_ok() {
            self.scene
                .establish_scene_state_for_framebuffer(self.gl, composition_target.framebuffer);
        }
        result.map(|_| ())
    }

    pub(super) fn execute_effect_graph_with_overlays(
        &mut self,
        graph: &CompiledFrameGraph,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
        repaint_plan: &RepaintPlan,
        demand: &oblivion_one::effects::EffectExecutionDemand,
        selection: &EffectExecutionSelection,
    ) -> RendererResult<EffectExecutionStats> {
        self.execute_effect_graph_with_overlays_config(
            graph,
            framebuffer_origin,
            repaint_plan,
            demand,
            selection,
            *super::super::effects::effect_debug_config(),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::egl_renderer) fn execute_effect_graph_with_overlays_config(
        &mut self,
        graph: &CompiledFrameGraph,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
        repaint_plan: &RepaintPlan,
        demand: &oblivion_one::effects::EffectExecutionDemand,
        selection: &EffectExecutionSelection,
        debug_config: EffectDebugConfig,
        scene_replay_work_mode_override: Option<SceneReplayWorkMode>,
    ) -> RendererResult<EffectExecutionStats> {
        self.execute_effect_graph_with_overlays_config_and_bindings(
            graph,
            framebuffer_origin,
            repaint_plan,
            demand,
            selection,
            debug_config,
            scene_replay_work_mode_override,
            HashMap::default(),
            #[cfg(test)]
            None,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::egl_renderer) fn execute_effect_graph_with_terminal_replay(
        &mut self,
        graph: &CompiledFrameGraph,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
        repaint_plan: &RepaintPlan,
        demand: &oblivion_one::effects::EffectExecutionDemand,
        selection: &EffectExecutionSelection,
        debug_config: EffectDebugConfig,
        scene_replay_work_mode_override: Option<SceneReplayWorkMode>,
        terminal_replay: &mut super::super::effects::TerminalBoundaryReplayExecution,
    ) -> RendererResult<EffectExecutionStats> {
        self.execute_effect_graph_with_overlays_config_and_bindings(
            graph,
            framebuffer_origin,
            repaint_plan,
            demand,
            selection,
            debug_config,
            scene_replay_work_mode_override,
            HashMap::default(),
            #[cfg(test)]
            Some(terminal_replay),
        )
    }

    fn execute_effect_graph_with_overlays_config_and_bindings(
        &mut self,
        graph: &CompiledFrameGraph,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
        repaint_plan: &RepaintPlan,
        demand: &oblivion_one::effects::EffectExecutionDemand,
        selection: &EffectExecutionSelection,
        debug_config: EffectDebugConfig,
        scene_replay_work_mode_override: Option<SceneReplayWorkMode>,
        external_bindings: HashMap<GraphTextureId, GraphTextureBinding>,
        #[cfg(test)] mut terminal_replay: Option<
            &mut super::super::effects::TerminalBoundaryReplayExecution,
        >,
    ) -> RendererResult<EffectExecutionStats> {
        let mut prepared = {
            let mut context = self.effect_execution_context();
            super::super::effects::prepare_effect_graph_execution_with_external_bindings(
                &mut context,
                graph,
                framebuffer_origin,
                repaint_plan,
                demand,
                selection,
                debug_config,
                scene_replay_work_mode_override,
                external_bindings,
            )?
        };
        let promotes_checkpoint_cache = prepared.promotes_checkpoint_cache();
        let composition_target = prepared.composition_target();
        #[cfg(test)]
        let mut result = {
            let mut context = self.effect_execution_context();
            if let Some(terminal_replay) = terminal_replay.as_deref_mut() {
                super::super::effects::execute_prepared_effect_graph_core_with_terminal_replay(
                    &mut context,
                    &mut prepared,
                    terminal_replay,
                )
            } else {
                super::super::effects::execute_prepared_effect_graph_core(
                    &mut context,
                    &mut prepared,
                )
            }
        };
        #[cfg(not(test))]
        let mut result = {
            let mut context = self.effect_execution_context();
            super::super::effects::execute_prepared_effect_graph_core(&mut context, &mut prepared)
        };
        if result.is_ok() {
            let overlay_result = (|| {
                if self.effects.effect_trace.enabled() {
                    self.effects.effect_trace.overlay_boundary("begin");
                }
                self.draw_effect_overlays(prepared.overlay_rects(), framebuffer_origin)?;
                if self.effects.effect_trace.enabled() {
                    self.effects.effect_trace.overlay_boundary("end");
                }
                self.scene
                    .establish_scene_state_for_framebuffer(self.gl, composition_target.framebuffer);
                Ok(())
            })();
            if let Err(error) = overlay_result {
                result = Err(error);
            }
        }
        let result = {
            let mut context = self.effect_execution_context();
            super::super::effects::finish_prepared_effect_graph_execution(
                &mut context,
                prepared,
                result,
            )
        };
        if result.is_ok() && promotes_checkpoint_cache {
            promote_checkpoint_cache_causal_state(self.scene, self.effects, graph);
        }
        result
    }

    fn execute_effect_graph_with_precomputed_backdrop(
        &mut self,
        graph: &CompiledFrameGraph,
        precomputed: &CompiledPrecomputedBackdropPlan,
        shared_texture: &PooledEffectTexture,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
        repaint_plan: &RepaintPlan,
        demand: &oblivion_one::effects::EffectExecutionDemand,
        selection: &EffectExecutionSelection,
    ) -> RendererResult<EffectExecutionStats> {
        let bindings = precomputed
            .consumers
            .iter()
            .filter(|consumer| selection.executed_instances.contains(&consumer.instance))
            .map(|consumer| {
                (
                    consumer.texture,
                    GraphTextureBinding::precomputed_backdrop_alias(shared_texture.clone()),
                )
            })
            .collect();
        self.execute_effect_graph_with_overlays_config_and_bindings(
            graph,
            framebuffer_origin,
            repaint_plan,
            demand,
            selection,
            *super::super::effects::effect_debug_config(),
            None,
            bindings,
            #[cfg(test)]
            None,
        )
    }

    fn prepare_precomputed_backdrop(
        &mut self,
        plan: &CompiledPrecomputedBackdropPlan,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
    ) -> RendererResult<PrecomputedBackdropPreparation> {
        let size = self.scene.current_size;
        let cache_key = precomputed_backdrop_cache_key(self.scene, plan);
        let cached = match &cache_key {
            Some(key) => self.effects.effect_resources.take_precomputed_backdrop(key),
            None => {
                self.effects.effect_resources.clear_precomputed_backdrop();
                None
            }
        };
        if let Some(texture) = cached {
            return Ok(PrecomputedBackdropPreparation {
                texture,
                stats: EffectExecutionStats::default(),
                cache_key,
                cache_hit: true,
            });
        }
        let output_bounds = oblivion_one::effects::EffectRect::new(0, 0, size.0, size.1)
            .ok_or_else(|| std::io::Error::other("invalid precomputed backdrop output size"))?;
        let build = compile_precomputed_backdrop_build(plan, output_bounds);
        let capture_key = EffectTextureKey::new(
            build.capture.width,
            build.capture.height,
            EffectTextureFormat::Rgba8,
            EffectTextureFilter::Linear,
            build.capture.working_space,
        );
        let capture = self
            .effects
            .effect_resources
            .acquire(self.gl, capture_key)?;
        let mut context = self.effect_execution_context();
        let timing_scope = match context.replay_precomputed_backdrop_capture(
            &capture,
            plan.baseline_anchor,
            plan.baseline_visual_group,
            plan.baseline_anchor_scope,
            framebuffer_origin,
        ) {
            Ok(scope) => scope,
            Err(error) => {
                drop(context);
                let release = self.effects.effect_resources.release(capture);
                return match release {
                    Ok(()) => Err(error),
                    Err(release_error) => Err(release_error.into()),
                };
            }
        };
        drop(context);
        let dump_directory = shared_backdrop_dump_directory();
        if let Some(directory) = dump_directory.as_ref() {
            dump_effect_texture(
                self.gl,
                &mut self.effects.effect_resources,
                &capture,
                false,
                &directory.join("shared-capture.ppm"),
            );
            self.scene.establish_scene_state_for_framebuffer(
                self.gl,
                self.scene.active_output_framebuffer,
            );
        }
        let mut context = self.effect_execution_context();
        let build_result = super::super::effects::execute_precomputed_backdrop_build(
            &mut context,
            &build,
            capture,
            timing_scope,
            framebuffer_origin,
        );
        drop(context);
        if let (Some(directory), Ok((_, texture))) =
            (dump_directory.as_ref(), build_result.as_ref())
        {
            dump_effect_texture(
                self.gl,
                &mut self.effects.effect_resources,
                texture,
                true,
                &directory.join("shared-blurred.ppm"),
            );
            self.scene.establish_scene_state_for_framebuffer(
                self.gl,
                self.scene.active_output_framebuffer,
            );
        }
        match build_result {
            Ok((stats, texture)) => Ok(PrecomputedBackdropPreparation {
                texture,
                stats,
                cache_key,
                cache_hit: false,
            }),
            Err(error) => Err(error),
        }
    }

    fn effect_execution_context(&mut self) -> EffectExecutionContext<'_> {
        self.effect_execution_context_with_lifecycle_replay(true)
    }

    fn effect_execution_context_with_lifecycle_replay(
        &mut self,
        replay_lifecycle: bool,
    ) -> EffectExecutionContext<'_> {
        let Self {
            gl,
            scene,
            effects,
            resources,
            lifecycle,
            output_target_space,
            ..
        } = self;
        let (lifecycle_resources, lifecycle_dispatch) = lifecycle.replay_dispatch_parts();
        let lifecycle_dispatch = replay_lifecycle.then_some(lifecycle_dispatch);
        let texture_sources = SceneTextureSources {
            ordinary: resources.texture_view(),
            lifecycle: lifecycle_resources,
        };
        EffectExecutionContext::new_with_lifecycle_dispatch(
            gl,
            scene,
            effects,
            texture_sources,
            *output_target_space,
            lifecycle_dispatch,
        )
    }

    fn emit_precomputed_window_blur_telemetry(
        &self,
        planned: &PlannedFrame,
        state: &PrecomputedWindowBlurFrameTelemetry,
    ) {
        if !self.effects.effect_gpu_profiler.cache_telemetry_enabled() {
            return;
        }
        let policy = self.effects.precomputed_window_blur_policy.as_str();
        let eligible = planned.precomputed_eligible_instances;
        let baseline = planned.precomputed_backdrop.as_ref().map_or_else(
            || "none".to_owned(),
            |plan| plan.baseline_instance.get().to_string(),
        );
        let build_passes = if state.built {
            planned
                .precomputed_backdrop
                .as_ref()
                .map_or(0, |plan| plan.build_passes)
        } else {
            0
        };
        let frame_id = self.effects.effect_trace.frame_id().unwrap_or_default();
        let (capture_pixels, downsample_pixels, upsample_pixels) = if state.built {
            planned
                .precomputed_backdrop
                .as_ref()
                .map(|plan| precomputed_blur_pixel_work(plan, self.scene.current_size))
                .unwrap_or_default()
        } else {
            (0, 0, 0)
        };
        let (
            saved_captures,
            saved_downsamples,
            saved_upsamples,
            saved_capture_pixels,
            saved_downsample_pixels,
            saved_upsample_pixels,
        ) = if state.built && !state.fallback {
            planned
                .precomputed_backdrop
                .as_ref()
                .and_then(|precomputed| {
                    let graph = match planned.exact_execution_plan.as_deref()? {
                        oblivion_one::effects::FrameExecutionPlan::EffectGraph(graph) => graph,
                        oblivion_one::effects::FrameExecutionPlan::LegacyScene => return None,
                    };
                    let selected = precomputed
                        .consumers
                        .iter()
                        .filter(|consumer| {
                            planned.effect_selection.as_ref().is_some_and(|selection| {
                                selection.executed_instances.contains(&consumer.instance)
                            })
                        })
                        .map(|consumer| consumer.instance)
                        .collect::<Vec<_>>();
                    let exact_captures =
                        graph_pass_work(graph, &selected, RenderPassKind::SceneCapture);
                    let exact_downsamples =
                        graph_pass_work(graph, &selected, RenderPassKind::DualKawaseDownsample);
                    let exact_upsamples =
                        graph_pass_work(graph, &selected, RenderPassKind::DualKawaseUpsample);
                    let (shared_capture, shared_down, shared_up) =
                        precomputed_blur_pixel_work(precomputed, self.scene.current_size);
                    let shared_down_count = usize::from(precomputed.blur.passes);
                    Some((
                        exact_captures.0.saturating_sub(1),
                        exact_downsamples.0.saturating_sub(shared_down_count),
                        exact_upsamples.0.saturating_sub(shared_down_count),
                        exact_captures.1.saturating_sub(shared_capture),
                        exact_downsamples.1.saturating_sub(shared_down),
                        exact_upsamples.1.saturating_sub(shared_up),
                    ))
                })
                .unwrap_or_default()
        } else {
            (0, 0, 0, 0, 0, 0)
        };
        // Preformat so stderr receives one write instead of one per argument.
        let line = format!(
            "typhon effect: event=precomputed_window_blur precomputed_window_blur_frame_id={} precomputed_window_blur_policy={} precomputed_window_blur_eligible_instances={} precomputed_window_blur_consumers={} precomputed_window_blur_built={} precomputed_window_blur_cache_hit={} precomputed_window_blur_fallback={} precomputed_window_blur_fallback_reason={} precomputed_window_blur_baseline_instance={} precomputed_window_blur_build_passes={} precomputed_window_blur_saved_scene_captures={} precomputed_window_blur_saved_kawase_downsamples={} precomputed_window_blur_saved_kawase_upsamples={} precomputed_window_blur_capture_pixels={} precomputed_window_blur_downsample_pixels={} precomputed_window_blur_upsample_pixels={} precomputed_window_blur_saved_capture_pixels={} precomputed_window_blur_saved_downsample_pixels={} precomputed_window_blur_saved_upsample_pixels={}",
            frame_id,
            policy,
            eligible,
            state.consumers,
            state.built,
            state.cache_hit,
            state.fallback,
            state.fallback_reason,
            baseline,
            build_passes,
            saved_captures,
            saved_downsamples,
            saved_upsamples,
            capture_pixels,
            downsample_pixels,
            upsample_pixels,
            saved_capture_pixels,
            saved_downsample_pixels,
            saved_upsample_pixels,
        );
        eprintln!("{line}");
    }

    fn draw_textured_layers(
        &mut self,
        plan: &RepaintPlan,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
        replay_lifecycle: bool,
        draw_external_overlays: bool,
    ) -> RendererResult<()> {
        self.scene
            .establish_scene_state_for_framebuffer(self.gl, self.scene.active_output_framebuffer);
        let clear_alpha = if self.scene.clear_transparent {
            0.0
        } else {
            1.0
        };
        unsafe { self.gl.clear_color(0.0, 0.0, 0.0, clear_alpha) };

        let execution = plan
            .render_execution(
                self.scene.current_size.0,
                self.scene.current_size.1,
                framebuffer_origin,
            )
            .ok_or_else(|| std::io::Error::other("repaint execution conversion failed"))?;
        let region_plan_valid = self
            .scene
            .scene_region_plan
            .is_executable_for(&self.scene.commands);
        let region_execution_requested = self.scene.frame_stats.base_region_legacy_mode_frames == 0
            && self.scene.scene_region_plan.fallback.is_none();
        if region_execution_requested && !region_plan_valid {
            self.scene.frame_stats.base_region_legacy_fallbacks = self
                .scene
                .frame_stats
                .base_region_legacy_fallbacks
                .saturating_add(1);
        }
        let use_region_execution = region_execution_requested
            && region_plan_valid
            && !self.scene.scene_region_plan.repairs.is_empty();
        if use_region_execution {
            let repair_count = self.scene.scene_region_plan.repairs.len();
            for repair_index in 0..repair_count {
                let repair = self.scene.scene_region_plan.repairs[repair_index];
                self.scene.set_scene_scissor(self.gl, Some(repair));
                unsafe {
                    self.gl.clear(glow::COLOR_BUFFER_BIT);
                }
            }
            self.scene.set_scene_scissor(self.gl, None);
            self.effect_execution_context_with_lifecycle_replay(replay_lifecycle)
                .draw_scene_region_plan()?;
            if draw_external_overlays {
                // Overlays blend; overlapping repairs would draw them twice.
                let repairs = super::super::effects::disjoint_scissor_rects(
                    self.scene.scene_region_plan.repairs.to_vec(),
                );
                for repair in repairs {
                    self.draw_command_batch(false, Some(repair), replay_lifecycle)?;
                }
            }
            self.scene.frame_stats.scissor_passes = repair_count;
        } else {
            match execution {
                RenderExecution::Full => {
                    unsafe {
                        self.gl.disable(glow::SCISSOR_TEST);
                        self.gl.clear(glow::COLOR_BUFFER_BIT);
                    }
                    self.draw_command_batch(true, None, replay_lifecycle)?;
                    if draw_external_overlays {
                        self.draw_command_batch(false, None, replay_lifecycle)?;
                    }
                }
                RenderExecution::Scissored {
                    scissors,
                    disable_scissor_after,
                } => {
                    unsafe {
                        self.gl.enable(glow::SCISSOR_TEST);
                    }
                    let mut draw_result = Ok(());
                    for phase in legacy_scene_scissored_phase_plan(scissors.len()) {
                        if draw_result.is_err() {
                            break;
                        }
                        match phase {
                            LegacySceneScissoredPhase::BaseRepair(index) => {
                                let [x, y, width, height] = scissors[index];
                                unsafe {
                                    self.gl.scissor(x, y, width, height);
                                    self.gl.clear(glow::COLOR_BUFFER_BIT);
                                }
                                let output_rect = super::super::gl_scissor_to_output_rect(
                                    [x, y, width, height],
                                    self.scene.current_size.1,
                                    framebuffer_origin,
                                );
                                draw_result =
                                    self.draw_command_batch(true, output_rect, replay_lifecycle);
                            }
                            LegacySceneScissoredPhase::RestoreRepairScissor(index) => {
                                let [x, y, width, height] = scissors[index];
                                unsafe {
                                    self.gl.enable(glow::SCISSOR_TEST);
                                    self.gl.scissor(x, y, width, height);
                                }
                            }
                            LegacySceneScissoredPhase::ExternalOverlays(index) => {
                                // All overlays at once over disjoint rects:
                                // overlapping scissors would blend them twice.
                                if draw_external_overlays && index == 0 {
                                    let rects = super::super::effects::disjoint_scissor_rects(
                                        scissors
                                            .iter()
                                            .filter_map(|scissor| {
                                                super::super::gl_scissor_to_output_rect(
                                                    *scissor,
                                                    self.scene.current_size.1,
                                                    framebuffer_origin,
                                                )
                                            })
                                            .collect(),
                                    );
                                    for rect in rects {
                                        draw_result = self.draw_command_batch(
                                            false,
                                            Some(rect),
                                            replay_lifecycle,
                                        );
                                        if draw_result.is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if disable_scissor_after {
                        unsafe {
                            self.gl.disable(glow::SCISSOR_TEST);
                        }
                    }
                    draw_result?;
                    self.scene.frame_stats.scissor_passes = scissors.len();
                }
            }
        }

        unsafe {
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.bind_texture(glow::TEXTURE_2D, None);
        }
        Ok(())
    }

    fn prepare_lifecycle_visual_sources(
        &mut self,
        plan: &RepaintPlan,
        framebuffer_origin: super::super::OutputFramebufferOrigin,
    ) -> RendererResult<()> {
        let Self {
            gl,
            scene,
            effects,
            resources,
            lifecycle,
            output_target_space,
            ..
        } = self;
        let target_space = super::super::lifecycle::LifecycleRenderTargetSpace::output(
            output_target_space.output_size(),
            framebuffer_origin,
        );
        let mut context =
            LifecycleRenderContext::new(gl, scene, effects, resources.texture_view(), target_space);
        lifecycle.prepare_visual_sources(&mut context, plan, framebuffer_origin)
    }

    fn draw_effect_overlays(
        &mut self,
        rects: &[OutputRect],
        framebuffer_origin: super::super::OutputFramebufferOrigin,
    ) -> RendererResult<()> {
        self.effect_execution_context()
            .draw_effect_overlays(rects, framebuffer_origin)
    }

    fn draw_command_batch(
        &mut self,
        scene: bool,
        scissor: Option<OutputRect>,
        replay_lifecycle: bool,
    ) -> RendererResult<()> {
        self.effect_execution_context_with_lifecycle_replay(replay_lifecycle)
            .draw_command_batch(scene, scissor)
    }
}

enum SharedPreparationOutcome<T> {
    Ready(T),
    Failed,
}

/// The cache key of the shared backdrop `plan` replays this frame. The
/// shared backdrop is reusable only when every replayed command is comparable
/// through the causal snapshot and the snapshot matches the current output.
pub(in crate::egl_renderer) fn precomputed_backdrop_cache_key(
    scene: &super::super::scene_state::SceneRenderState,
    plan: &CompiledPrecomputedBackdropPlan,
) -> Option<PrecomputedBackdropCacheKey> {
    let size = scene.current_size;
    let (prefix_end, _) = composition_range_with_metadata(
        &scene.commands,
        &scene.capture_layers,
        &scene.capture_visual_groups,
        plan.baseline_anchor,
        plan.baseline_visual_group,
        plan.baseline_anchor_scope,
    );
    scene
        .current_checkpoint_scene_causal_snapshot
        .as_ref()
        .and_then(|snapshot| {
            (snapshot.output_size == size
                && prefix_end <= snapshot.commands.len()
                && snapshot.commands[..prefix_end]
                    .iter()
                    .all(|command| command.pixel_source.is_some()))
            .then(|| {
                PrecomputedBackdropCacheKey::new(
                    size,
                    plan.blur,
                    plan.working_space,
                    snapshot.commands[..prefix_end].to_vec(),
                )
            })
        })
}

/// Whether the stored shared backdrop holds exactly what `plan` would replay
/// this frame: the execution will take it as a cache hit, so its pixels are
/// those of the frame that stored it. Compares without building the key.
pub(in crate::egl_renderer) fn stored_precomputed_backdrop_current(
    scene: &super::super::scene_state::SceneRenderState,
    resources: &super::super::effects::EffectGlResourceCache,
    plan: &CompiledPrecomputedBackdropPlan,
) -> bool {
    let (Some(stored), Some(snapshot)) = (
        resources.stored_precomputed_backdrop_key(),
        scene.current_checkpoint_scene_causal_snapshot.as_ref(),
    ) else {
        return false;
    };
    let (prefix_end, _) = composition_range_with_metadata(
        &scene.commands,
        &scene.capture_layers,
        &scene.capture_visual_groups,
        plan.baseline_anchor,
        plan.baseline_visual_group,
        plan.baseline_anchor_scope,
    );
    snapshot.output_size == scene.current_size
        && prefix_end <= snapshot.commands.len()
        && stored.matches_blur(plan.blur, plan.working_space)
        && stored.matches_prefix(scene.current_size, &snapshot.commands[..prefix_end])
}

fn dispatch_shared_preparation<T, R>(
    result: Result<T, ()>,
    dispatch: impl FnOnce(SharedPreparationOutcome<T>) -> R,
) -> R {
    dispatch(match result {
        Ok(value) => SharedPreparationOutcome::Ready(value),
        Err(()) => SharedPreparationOutcome::Failed,
    })
}

fn graph_pass_work(
    graph: &CompiledFrameGraph,
    owners: &[oblivion_one::effects::EffectInstanceId],
    kind: RenderPassKind,
) -> (usize, u64) {
    graph
        .passes
        .iter()
        .filter(|pass| owners.contains(&pass.instance) && pass.kind == kind)
        .fold((0, 0), |(count, pixels), pass| {
            let pass_pixels = pass
                .output
                .and_then(|output| graph.textures.iter().find(|texture| texture.id == output))
                .map_or(0, |texture| {
                    u64::from(texture.width).saturating_mul(u64::from(texture.height))
                });
            (count.saturating_add(1), pixels.saturating_add(pass_pixels))
        })
}

fn precomputed_blur_pixel_work(
    plan: &CompiledPrecomputedBackdropPlan,
    size: (u32, u32),
) -> (u64, u64, u64) {
    let pixels = |width: u32, height: u32| u64::from(width).saturating_mul(u64::from(height));
    let processing_width = (f64::from(size.0) * f64::from(plan.blur.scale))
        .ceil()
        .max(1.0) as u32;
    let processing_height = (f64::from(size.1) * f64::from(plan.blur.scale))
        .ceil()
        .max(1.0) as u32;
    let ceil_div =
        |value: u32, divisor: u32| value.saturating_add(divisor.saturating_sub(1)) / divisor.max(1);
    let mut downsample = 0_u64;
    for level in 1..=plan.blur.passes {
        let divisor = 1_u32 << level.min(31);
        downsample = downsample.saturating_add(pixels(
            ceil_div(processing_width, divisor),
            ceil_div(processing_height, divisor),
        ));
    }
    let mut upsample = 0_u64;
    for level in (0..plan.blur.passes).rev() {
        let divisor = 1_u32 << level.min(31);
        upsample = upsample.saturating_add(pixels(
            ceil_div(processing_width, divisor),
            ceil_div(processing_height, divisor),
        ));
    }
    (pixels(size.0, size.1), downsample, upsample)
}

#[cfg(test)]
mod shared_preparation_tests {
    use super::*;

    #[test]
    fn shared_prepare_failure_selects_exact_before_optimized_output_mutation() {
        let mut events = Vec::new();
        let mut temporary_release_count = 0;
        let mut optimized_output_mutated = false;
        let mut exact_executed = false;

        events.push("precomputed_candidate_selected");
        events.push("shared_prepare_started");
        let preparation = Err::<(), ()>(());
        dispatch_shared_preparation(preparation, |outcome| match outcome {
            SharedPreparationOutcome::Ready(()) => {
                optimized_output_mutated = true;
                events.push("optimized_output_mutated");
            }
            SharedPreparationOutcome::Failed => {
                events.push("fallback_reason=shared_prepare_failed");
                temporary_release_count += 1;
                events.push("shared_temporary_released");
                events.push("exact_graph_selected");
                exact_executed = true;
                events.push("exact_graph_executed");
            }
        });

        assert_eq!(
            events,
            [
                "precomputed_candidate_selected",
                "shared_prepare_started",
                "fallback_reason=shared_prepare_failed",
                "shared_temporary_released",
                "exact_graph_selected",
                "exact_graph_executed",
            ]
        );
        assert!(!optimized_output_mutated);
        assert!(exact_executed);
        assert_eq!(temporary_release_count, 1);
    }
}

pub(in crate::egl_renderer) fn promote_checkpoint_cache_causal_state(
    scene: &mut SceneRenderState,
    effects: &mut super::super::effects::EffectRuntime,
    graph: &CompiledFrameGraph,
) {
    scene.ensure_capture_command_metadata();
    let frame_serial = effects.effect_resources.checkpoint_frame_serial();
    if let Some(snapshot) = scene.current_checkpoint_scene_causal_snapshot.as_ref() {
        let causal_effects = build_checkpoint_causal_effects(
            snapshot,
            Some(graph),
            &scene.commands,
            &scene.capture_layers,
            &scene.capture_visual_groups,
            scene,
            effects.regional_retained_damage,
        );
        effects.effect_resources.promote_checkpoint_causal_state(
            frame_serial,
            snapshot,
            causal_effects,
            super::super::checkpoint::graph_preserves_ordinary_prefix(graph),
            &mut scene.checkpoint_command_arena,
        );
        scene.frame_stats.checkpoint_arena_reused_commands = scene.checkpoint_command_arena.reused;
        scene.frame_stats.checkpoint_arena_reserved_bytes =
            scene.checkpoint_command_arena.reserved_bytes();
    } else {
        effects
            .effect_resources
            .invalidate_checkpoint_causal_state();
    }
}

fn build_checkpoint_causal_effects(
    scene: &super::super::EglCheckpointSceneCausalSnapshot,
    graph: Option<&CompiledFrameGraph>,
    commands: &[super::super::geometry::EglDrawCommand],
    capture_layers: &[super::super::effects::CaptureLayer],
    capture_visual_groups: &[Option<oblivion_one::compositor::VisualGroupId>],
    render_scene: &SceneRenderState,
    regional_retained_damage: bool,
) -> HashMap<oblivion_one::effects::EffectInstanceId, CheckpointEffectCausalState> {
    let mut effects = HashMap::default();
    if let Some(graph) = graph {
        let passes_by_id = graph
            .passes
            .iter()
            .map(|pass| (pass.id, pass))
            .collect::<HashMap<_, _>>();
        for instance in &graph.instances {
            let scene_captures = graph
                .passes
                .iter()
                .filter(|pass| {
                    pass.instance == instance.id && pass.kind == RenderPassKind::SceneCapture
                })
                .collect::<Vec<_>>();
            let has_surface_capture = graph.passes.iter().any(|pass| {
                pass.instance == instance.id && pass.kind == RenderPassKind::SurfaceCapture
            });
            let capture_dependencies = scene_captures
                .first()
                .and_then(|pass| {
                    pass.checkpoint_dependencies
                        .iter()
                        .map(|dependency| {
                            passes_by_id
                                .get(dependency)
                                .map(|dependency_pass| dependency_pass.instance)
                        })
                        .collect::<Option<Vec<_>>>()
                })
                .unwrap_or_default();
            effects.insert(
                instance.id,
                CheckpointEffectCausalState {
                    semantic_signature: instance.semantic_signature,
                    composite_evidence: (regional_retained_damage || scene_captures.is_empty())
                        .then(|| {
                            super::super::checkpoint::checkpoint_composite_evidence(
                                render_scene,
                                graph,
                                instance,
                            )
                        })
                        .flatten(),
                    frame_demand: instance.frame_demand,
                    causal_backdrop_only: scene_captures.len() == 1 && !has_surface_capture,
                    capture_owner_root: scene_captures.first().and_then(|pass| {
                        scene.presentation_owner_for_visual_group(pass.visual_group)
                    }),
                    composition_boundary: scene_captures.first().map(|pass| {
                        let (draw_end, _) = composition_range_with_metadata(
                            commands,
                            capture_layers,
                            capture_visual_groups,
                            pass.anchor,
                            pass.visual_group,
                            pass.anchor_scope,
                        );
                        (draw_end, pass.anchor, pass.visual_group, pass.anchor_scope)
                    }),
                    dependencies: capture_dependencies,
                },
            );
        }
    }
    effects
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::egl_renderer) enum LegacySceneScissoredPhase {
    BaseRepair(usize),
    RestoreRepairScissor(usize),
    ExternalOverlays(usize),
}

#[derive(Debug, Clone, Copy)]
pub(in crate::egl_renderer) struct LegacySceneScissoredPhasePlan {
    repair_count: usize,
    index: usize,
}

impl Iterator for LegacySceneScissoredPhasePlan {
    type Item = LegacySceneScissoredPhase;

    fn next(&mut self) -> Option<Self::Item> {
        let phase = if self.index < self.repair_count {
            LegacySceneScissoredPhase::BaseRepair(self.index)
        } else {
            let offset = self.index - self.repair_count;
            let repair = offset / 2;
            if repair >= self.repair_count {
                return None;
            }
            match offset % 2 {
                0 => LegacySceneScissoredPhase::RestoreRepairScissor(repair),
                _ => LegacySceneScissoredPhase::ExternalOverlays(repair),
            }
        };
        self.index = self.index.saturating_add(1);
        Some(phase)
    }
}

pub(in crate::egl_renderer) fn legacy_scene_scissored_phase_plan(
    repair_count: usize,
) -> LegacySceneScissoredPhasePlan {
    LegacySceneScissoredPhasePlan {
        repair_count,
        index: 0,
    }
}

/// `TYPHON_EFFECT_DUMP_SHARED_BACKDROP=<dir>` writes the first shared
/// backdrop capture and its blurred result as PPM images (diagnostic).
fn shared_backdrop_dump_directory() -> Option<std::path::PathBuf> {
    static DUMPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let directory = std::env::var_os("TYPHON_EFFECT_DUMP_SHARED_BACKDROP")?;
    (!DUMPED.swap(true, std::sync::atomic::Ordering::Relaxed))
        .then(|| std::path::PathBuf::from(directory))
}

fn dump_effect_texture(
    gl: &glow::Context,
    resources: &mut super::super::effects::EffectGlResourceCache,
    texture: &PooledEffectTexture,
    float: bool,
    path: &std::path::Path,
) {
    use glow::HasContext;
    let (width, height) = (texture.key.width as usize, texture.key.height as usize);
    let Ok(framebuffer) = resources.bind_draw_target(gl, texture) else {
        eprintln!(
            "typhon effect: shared backdrop dump could not bind {}",
            path.display()
        );
        return;
    };
    // bind_draw_target binds only the draw framebuffer; read_pixels reads the
    // read framebuffer.
    unsafe { gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer)) };
    let mut rgb = Vec::with_capacity(width * height * 3);
    unsafe {
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        if float {
            let mut pixels = vec![0_u16; width * height * 4];
            gl.read_pixels(
                0,
                0,
                width as i32,
                height as i32,
                glow::RGBA,
                glow::HALF_FLOAT,
                glow::PixelPackData::Slice(Some(bytemuck::cast_slice_mut(&mut pixels))),
            );
            let error = gl.get_error();
            if error != glow::NO_ERROR {
                eprintln!("typhon effect: shared backdrop dump read error 0x{error:x}");
            }
            for row in (0..height).rev() {
                for pixel in pixels[row * width * 4..(row + 1) * width * 4].chunks_exact(4) {
                    for channel in &pixel[..3] {
                        // Linear working space; encode roughly for viewing.
                        let value = half_to_f32(*channel).clamp(0.0, 1.0).powf(1.0 / 2.2);
                        rgb.push((value * 255.0) as u8);
                    }
                }
            }
        } else {
            let mut pixels = vec![0_u8; width * height * 4];
            gl.read_pixels(
                0,
                0,
                width as i32,
                height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
            for row in (0..height).rev() {
                for pixel in pixels[row * width * 4..(row + 1) * width * 4].chunks_exact(4) {
                    rgb.extend_from_slice(&pixel[..3]);
                }
            }
        }
    }
    resources.unbind_render_target(gl);
    let mut file = format!("P6\n{width} {height}\n255\n").into_bytes();
    file.extend_from_slice(&rgb);
    match std::fs::write(path, file) {
        Ok(()) => eprintln!(
            "typhon effect: shared backdrop dumped to {}",
            path.display()
        ),
        Err(error) => eprintln!("typhon effect: shared backdrop dump failed: {error}"),
    }
}

fn half_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((bits >> 10) & 0x1f);
    let mantissa = f32::from(bits & 0x03ff);
    match exponent {
        0 => sign * mantissa * 2_f32.powi(-24),
        31 => sign * f32::INFINITY,
        _ => sign * (1.0 + mantissa / 1024.0) * 2_f32.powi(exponent - 15),
    }
}
