//! Effect execution façade. Sessions prepare bindings, run the graph core,
//! and explicitly finalize those bindings. The renderer composes lifecycle and
//! ordinary overlays between core execution and finalization, with the outer
//! session still owning its checked-out resources and logical trace phase.
//!
//! Scene replay uses a temporary concrete context over authoritative owners;
//! neither sessions nor contexts own renderer resources or retained visuals.

use rustc_hash::FxHashMap as HashMap;
use std::{io, time::Instant};

use glow::HasContext;
use oblivion_one::effects::{
    CompiledFrameGraph, CompiledPrecomputedBackdropBuild, CompiledRenderPass, EffectAlphaMode,
    EffectColorConversion, EffectExecutionDemand, EffectFrameDemand, EffectInstanceId,
    EffectNodeKind, EffectRect, EffectRegion, GraphPassId, GraphTextureId, GraphTextureSource,
    INTERNAL_EFFECT_SHADER_MODULE_BLEND, INTERNAL_EFFECT_SHADER_MODULE_FRAGMENT,
    INTERNAL_EFFECT_SHADER_MODULE_MASK, MAX_EFFECT_REGION_RECTS, RenderPassKind, ShaderModuleId,
    logical_rect_to_physical_coverage,
};

use super::super::damage::{OutputDamage, RepaintPlan};
use super::super::geometry::{
    EglDrawCommand, EglDrawLayer, EglTexturedVertex, EglVisibilityDecision, OcclusionPolicy,
    SurfaceConsumerPlan, SurfaceSampling, add_surface_consumers_for_capture_indices,
    add_surface_consumers_for_command_range, plan_capture_visibility,
};
use super::super::{
    EffectExecutionTargets, EffectFramebufferTarget, EglRect, GlesSceneFrameStats,
    OutputFramebufferOrigin, OutputRect, RendererResult, SceneRenderState, SceneTextureSources,
    VisualGroupId, intersect_output_rect, output_rect_for_egl_clip,
};
use super::gpu_timing::{
    CaptureExecutionTimingSummary, CaptureTimingMetadata, CaptureTimingMode,
    CompositeSceneReplayExecutionDetail, CompositeSceneReplayWork, PassTimingWork,
    ReplayCaptureExecutionDetail, SceneReplayExecutionDetail, SceneReplayWork,
};
use super::{CanonicalBlurSemanticsPolicy, fragment_shader_variant, upsample_shader_variant};
use super::{
    CapturePathFallbackReason, CheckpointCapturePath, EffectDebugCaptureMode, EffectDebugConfig,
    EffectDebugKawaseMode, EffectRuntime, FrameTraceSummary, PassTraceSummary, blur, capture,
    effect_debug_config,
    resources::{
        CheckpointCacheAdmissionStats, CheckpointCacheCompatibility, CheckpointCapturePreparation,
        EffectTextureFilter, EffectTextureFormat, EffectTextureKey, GraphTextureBinding,
        GraphTextureReleaseSchedule, PooledEffectTexture, PreparedCheckpointCaptures,
        checkpoint_capture_cache_key, estimate_graph_peak_bytes,
    },
    shader_cache::{ShaderProgramCache, ShaderProgramKey},
};

mod context;
pub(in crate::egl_renderer) use context::EffectExecutionContext;
mod selection;
#[cfg(test)]
pub(crate) use selection::plan_effect_surface_consumers;
#[cfg(test)]
pub(crate) use selection::plan_effect_surface_consumers_with_debug_config;
pub(crate) use selection::plan_effect_surface_consumers_with_metadata;
pub(crate) use selection::{EffectExecutionSelection, select_effect_execution};
mod session;
#[cfg(test)]
pub(crate) use session::checkpoint_capture_cache_candidates;
pub(crate) use session::execute_effect_graph_for_lifecycle;
pub(crate) use session::execute_precomputed_backdrop_build;
#[cfg(test)]
pub(crate) use session::execute_prepared_effect_graph_core_with_terminal_replay;
#[cfg(test)]
pub(crate) use session::prepare_effect_graph_execution;
#[cfg(test)]
pub(crate) use session::{
    execute_effect_graph, execute_effect_graph_with_debug_config,
    execute_effect_graph_with_debug_config_and_scene_replay_mode,
};
pub(in crate::egl_renderer) use session::{
    execute_prepared_effect_graph_core, finish_prepared_effect_graph_execution,
    prepare_effect_graph_execution_with_external_bindings,
};
mod graph_runner;
use graph_runner::*;
#[cfg(test)]
pub(crate) use graph_runner::{
    DiagnosticTextureCapture, TerminalBoundaryReplay, TerminalBoundaryReplayExecution,
    TerminalDiagnosticStage,
};
mod planning;
use planning::*;
mod gl_state;
pub(crate) use gl_state::canonical_offscreen_dither_restore;
#[cfg(test)]
pub(crate) use gl_state::{DitherStateRestore, set_dither_state_with_restore};
mod validation;
pub(crate) use validation::EffectExecutionInvariantError;
use validation::*;
mod telemetry;
pub(super) mod texture_formats;
pub(crate) use telemetry::EffectExecutionStats;
#[cfg(test)]
pub(in crate::egl_renderer) use telemetry::composition_range;
pub(in crate::egl_renderer) use telemetry::composition_range_with_metadata;
use telemetry::*;
mod pass_exec;
#[cfg(test)]
pub(crate) use pass_exec::with_test_offscreen_dither_policy;
use pass_exec::*;
pub(crate) use pass_exec::{EffectPassBlendMode, establish_effect_pass_blend_state};
mod capture_exec;
mod shared_capture;
#[cfg(test)]
use capture_exec::SceneWorkPreservation;
use capture_exec::*;
mod replay;
pub(crate) use replay::SceneReplayWorkMode;
pub(crate) use replay::disjoint_scissor_rects;
#[cfg(test)]
pub(crate) use replay::replay_capture_region_layout;
use replay::*;
mod checkpoint;
use checkpoint::*;
mod pass_counters;
mod retained;
#[cfg(test)]
pub(crate) use checkpoint::{
    checkpoint_causal_stability_plan, checkpoint_causal_stability_plan_with_shared_backdrop,
    checkpoint_update_rects_for_test,
};
pub(crate) use pass_counters::{
    effect_pass_counters_json, record_demotion, record_effect_scene, record_shared_backdrop,
    sample_demotion, sample_effect_scene,
};
#[cfg(test)]
pub(crate) use retained::retained_output_candidates;
pub(crate) use retained::{
    RetainedOutputPlan, exec_trace_requested, plan_retained_effect_outputs,
    retained_effect_output_counters, scene_trace_frame_pending, scene_trace_probe_size,
    set_exec_trace_requested, set_retained_effect_outputs_enabled, set_scene_trace_frames,
    set_scene_trace_probe, set_scene_trace_probe_size, take_scene_trace_frame,
    take_scene_trace_probe,
};
use retained::{retained_output_plan_for_graph, retained_trace};

mod shaders;
#[cfg(test)]
pub(crate) use shaders::RGBA16F_RTZ_GLSL;
pub(crate) use shaders::{
    BLEND_STAGE_FRAGMENT_SHADER, COMPOSITE_FRAGMENT_SHADER, COPY_FRAGMENT_SHADER,
    FRAGMENT_STAGE_FRAGMENT_CANONICAL_SHADER, FRAGMENT_STAGE_FRAGMENT_SHADER,
    MASK_STAGE_FRAGMENT_SHADER, NORMALIZE_FRAGMENT_SHADER,
    TERMINAL_KAWASE_COMPOSITE_CANONICAL_FRAGMENT_SHADER, TERMINAL_KAWASE_COMPOSITE_FRAGMENT_SHADER,
    TERMINAL_KAWASE_COMPOSITE_GLASS_FRAGMENT_SHADER,
};
#[cfg(test)]
pub(crate) use shaders::{
    DIAGNOSTIC_KAWASE_ONLY_FRAGMENT_SHADER, DIAGNOSTIC_LEGACY_UP2_FRAGMENT_SHADER,
    DIAGNOSTIC_MATERIAL_COMPOSITE_FRAGMENT_SHADER, DIAGNOSTIC_MATERIAL_COMPOSITE_VERTEX_SHADER,
    DIAGNOSTIC_TERMINAL_UP2_FRAGMENT_STAGE_SHADER, diagnostic_fragment_stage_boundary_probe_shader,
    diagnostic_fragment_stage_q2_shader, diagnostic_kawase_only_channel_bits_shader,
    diagnostic_kawase_only_shader, diagnostic_legacy_up2_canonical_shader,
    diagnostic_terminal_shader_with_virtual_boundaries,
};

#[cfg(test)]
pub(crate) fn capture_scene_work_preservation(
    renderer: &mut super::super::GlesSceneRenderer,
    output_size: (u32, u32),
    framebuffer_origin: OutputFramebufferOrigin,
    extra_scene_work: &[OutputRect],
) -> RendererResult<SceneWorkPreservation> {
    let mut context = renderer.effect_execution_context();
    capture_scene_work_preservation_context(
        &mut context,
        output_size,
        framebuffer_origin,
        extra_scene_work,
    )
}

#[cfg(test)]
pub(crate) fn restore_scene_work_preservation(
    renderer: &mut super::super::GlesSceneRenderer,
    preservation: &SceneWorkPreservation,
) -> RendererResult<()> {
    let mut context = renderer.effect_execution_context();
    restore_scene_work_preservation_context(&mut context, preservation)
}

#[cfg(test)]
pub(crate) fn capture_output_region_to_graph_texture(
    renderer: &mut super::super::GlesSceneRenderer,
    target: &PooledEffectTexture,
    target_plan: &oblivion_one::effects::GraphTexturePlan,
    framebuffer_origin: OutputFramebufferOrigin,
) -> RendererResult<()> {
    let mut context = renderer.effect_execution_context();
    capture_output_region_to_graph_texture_context(
        &mut context,
        target,
        target_plan,
        framebuffer_origin,
    )
}

#[cfg(test)]
pub(crate) fn capture_output_region_to_graph_texture_shader_copy(
    renderer: &mut super::super::GlesSceneRenderer,
    target: &PooledEffectTexture,
    target_plan: &oblivion_one::effects::GraphTexturePlan,
    framebuffer_origin: OutputFramebufferOrigin,
    output_texture: glow::Texture,
) -> RendererResult<()> {
    let mut context = renderer.effect_execution_context();
    capture_output_region_to_graph_texture_shader_copy_context(
        &mut context,
        target,
        target_plan,
        framebuffer_origin,
        output_texture,
    )
}

#[cfg(test)]
pub(crate) fn capture_output_rects_to_graph_texture_shader_copy(
    renderer: &mut super::super::GlesSceneRenderer,
    target: &PooledEffectTexture,
    target_plan: &oblivion_one::effects::GraphTexturePlan,
    framebuffer_origin: OutputFramebufferOrigin,
    output_texture: glow::Texture,
    target_rects: &[OutputRect],
) -> RendererResult<()> {
    let mut context = renderer.effect_execution_context();
    capture_output_rects_to_graph_texture_shader_copy_context(
        &mut context,
        target,
        target_plan,
        framebuffer_origin,
        output_texture,
        target_rects,
    )
}

#[cfg(test)]
mod tests;
