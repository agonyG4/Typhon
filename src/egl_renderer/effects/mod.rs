mod blur;
mod canonical_blur_semantics;
pub(crate) use canonical_blur_semantics::{
    CanonicalBlurSemanticsPolicy, fragment_shader_variant, upsample_shader_variant,
};
mod capture;
mod checkpoint_dependency_pruning;
pub(crate) use checkpoint_dependency_pruning::CheckpointDependencyPruningPolicy;
mod executor;
mod gpu_timing;
pub(super) use gpu_timing::RepaintGpuTimer;
#[cfg(test)]
pub(crate) use gpu_timing::{ProfilerEnvGuard, SceneReplayWork};
mod metrics;
mod precomputed_window_blur;
pub(crate) use precomputed_window_blur::{
    PrecomputedWindowBlurPolicy, checkpoint_cache_enabled, effect_coverage_enabled,
    set_checkpoint_cache_enabled, set_effect_coverage_enabled, set_shared_backdrops_enabled,
    set_terminal_fusion_allowed, shared_backdrops_enabled, terminal_fusion_allowed,
};
mod terminal_blur_fusion;
#[cfg(test)]
pub(crate) use terminal_blur_fusion::TerminalBlurFusionPolicy;
pub(crate) use terminal_blur_fusion::{terminal_composite_shader_variant, terminal_fusion_enabled};
mod resources;
mod runtime;
mod shader_cache;
mod trace;

#[cfg(test)]
pub(crate) use blur::{
    DUAL_KAWASE_DOWNSAMPLE_LINEAR_SHADER, DUAL_KAWASE_UPSAMPLE_SHADER, DUAL_KAWASE_VERTEX_SHADER,
};
#[cfg(test)]
pub(crate) use executor::FRAGMENT_STAGE_FRAGMENT_SHADER;
#[cfg(test)]
pub(crate) use executor::canonical_offscreen_dither_restore;
#[cfg(test)]
pub(crate) use executor::with_test_offscreen_dither_policy;
#[cfg(test)]
pub(crate) use executor::{
    BLEND_STAGE_FRAGMENT_SHADER, EffectPassBlendMode, MASK_STAGE_FRAGMENT_SHADER,
    NORMALIZE_FRAGMENT_SHADER, RGBA16F_RTZ_GLSL, establish_effect_pass_blend_state,
};
#[cfg(test)]
pub(crate) const COPY_FRAGMENT_SHADER: &str = executor::COPY_FRAGMENT_SHADER;
#[cfg(test)]
pub(crate) const COMPOSITE_FRAGMENT_SHADER: &str = executor::COMPOSITE_FRAGMENT_SHADER;
pub(super) use capture::CaptureLayer;
pub(super) use executor::EffectExecutionContext;
pub(crate) use executor::SceneReplayWorkMode;
pub(super) use executor::composition_range_with_metadata;
#[cfg(test)]
pub(crate) use executor::execute_effect_graph_with_debug_config_and_scene_replay_mode;
pub(crate) use executor::execute_precomputed_backdrop_build;
#[cfg(test)]
pub(crate) use executor::execute_prepared_effect_graph_core_with_terminal_replay;
#[cfg(test)]
pub(crate) use executor::plan_effect_surface_consumers_with_debug_config;
pub(crate) use executor::plan_effect_surface_consumers_with_metadata;
#[cfg(test)]
pub(crate) use executor::prepare_effect_graph_execution;
#[cfg(test)]
pub(crate) use executor::replay_capture_region_layout;
#[cfg(test)]
pub(crate) use executor::retained_output_candidates;
#[cfg(test)]
pub(crate) use executor::{
    DiagnosticTextureCapture, TerminalBoundaryReplay, TerminalBoundaryReplayExecution,
    TerminalDiagnosticStage,
};
pub(crate) use executor::{EffectExecutionSelection, EffectExecutionStats, disjoint_scissor_rects};
pub(crate) use executor::{
    RetainedOutputPlan, exec_trace_requested, plan_retained_effect_outputs,
    retained_effect_output_counters, scene_trace_frame_pending, scene_trace_probe_size,
    set_exec_trace_requested, set_retained_effect_outputs_enabled, set_scene_trace_frames,
    set_scene_trace_probe, set_scene_trace_probe_size, take_scene_trace_frame,
    take_scene_trace_probe,
};
#[cfg(test)]
pub(crate) use executor::{
    capture_output_rects_to_graph_texture_shader_copy, checkpoint_update_rects_for_test,
};
#[cfg(test)]
pub(crate) use executor::{
    capture_output_region_to_graph_texture, capture_output_region_to_graph_texture_shader_copy,
};
#[cfg(test)]
pub(crate) use executor::{capture_scene_work_preservation, restore_scene_work_preservation};
#[cfg(test)]
pub(crate) use executor::{
    checkpoint_causal_stability_plan, checkpoint_causal_stability_plan_with_shared_backdrop,
};
pub(crate) use executor::{
    effect_pass_counters_json, record_demotion, record_effect_scene, record_shared_backdrop,
    sample_demotion, sample_effect_scene,
};
#[cfg(test)]
pub(crate) use executor::{execute_effect_graph, execute_effect_graph_with_debug_config};
pub(crate) use executor::{execute_effect_graph_for_lifecycle, select_effect_execution};
pub(super) use executor::{
    execute_prepared_effect_graph_core, finish_prepared_effect_graph_execution,
    prepare_effect_graph_execution_with_external_bindings,
};
pub(crate) use metrics::{EffectFailureReason, EffectGraphMetrics, graph_metrics};
#[cfg(test)]
pub(crate) use resources::checkpoint_capture_cache_key;
pub(crate) use resources::{
    EffectGlResourceCache, EffectTextureFilter, EffectTextureFormat, EffectTextureKey,
    GraphTextureBinding, PooledEffectTexture, PrecomputedBackdropCacheKey,
};
pub(super) use runtime::{EffectRuntime, EffectRuntimeCaptureSnapshot};
#[cfg(test)]
pub(crate) use shader_cache::ShaderProgramKey;
#[cfg(test)]
pub(crate) use shader_cache::generate_fragment_wrapper;
pub(crate) use shader_cache::{
    ShaderProgramCache, builtin_shader_program_count, shader_cache_capacity_for_custom_shaders,
};
pub(crate) use trace::{
    CapturePathFallbackReason, CheckpointCapturePath, DamageTraceSnapshot, EffectDebugCaptureMode,
    EffectDebugConfig, EffectDebugKawaseMode, EffectExecutionTrace,
    EffectRepaintProvenanceSnapshot, FrameTraceSummary, PassTraceSummary, RepaintPlanTraceSnapshot,
    effect_debug_config,
};
#[cfg(test)]
pub(crate) use trace::{
    clear_test_events as clear_effect_trace_test_events,
    take_test_events as take_effect_trace_test_events,
};
