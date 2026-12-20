use std::{ffi::c_void, time::Instant};

use glow::HasContext;

use super::super::program::create_capture_copy_program;
use super::super::*;
use super::canonical_blur_semantics::CanonicalBlurSemanticsPolicy;
use super::checkpoint_dependency_pruning::CheckpointDependencyPruningPolicy;
use super::gpu_timing::EffectGpuProfiler;
use super::precomputed_window_blur::PrecomputedWindowBlurPolicy;
use super::resources::EffectResourceBudgetConfig;
use super::terminal_blur_fusion::TerminalBlurFusionPolicy;
use super::{
    ShaderProgramCache, builtin_shader_program_count, shader_cache_capacity_for_custom_shaders,
};

/// Resolve startup requests once. Invalid dependency combinations remain
/// disabled; never implicitly turn on a prerequisite or relax a guard.
/// Tests can still set runtime fields directly for controlled A/B fixtures.
#[derive(Debug, Default, PartialEq, Eq)]
struct EffectStartupPolicies {
    regional_retained_damage: bool,
    regional_replay_capture: bool,
    adaptive_capture_cost: bool,
    shared_capture_dedup: bool,
    shared_blur_dedup: bool,
    whole_chain_dedup: bool,
    adaptive_graph_resources: bool,
    selective_resource_admission: bool,
    graph_eviction_forecast: bool,
    cost_aware_eviction: bool,
    gpu_aware_residency: bool,
    opportunity_gpu_residency: bool,
    adaptive_texture_formats: bool,
    physical_plan_memo: bool,
    incremental_sharing_plan: bool,
    unified_physical_plan: bool,
    incremental_resource_admission: bool,
    adaptive_admission_cost: bool,
    opportunity_admission_cost: bool,
    capture_aware_admission_cost: bool,
    pressure_aware_admission: bool,
    residency_aware_admission: bool,
    incremental_residency_forecast: bool,
    lazy_residency_forecast: bool,
    policy_residency_forecast: bool,
}

impl EffectStartupPolicies {
    fn resolve(requested: impl Fn(&str) -> bool, mut blocked: impl FnMut(&str, &str)) -> Self {
        let gpu_timing = requested("TYPHON_EFFECT_GPU_TIMING");
        let gpu_cost_model = requested("TYPHON_EFFECT_GPU_COST_MODEL");
        let mut qualify = |name: &str, prerequisites: bool, reason: &str| {
            let enabled = requested(name);
            if enabled && !prerequisites {
                blocked(name, reason);
            }
            enabled && prerequisites
        };
        let regional_retained_damage = qualify("TYPHON_EFFECT_REGIONAL_RETAINED_DAMAGE", true, "");
        let regional_replay_capture = qualify("TYPHON_EFFECT_REGIONAL_REPLAY_CAPTURE", true, "");
        let adaptive_capture_cost = qualify(
            "TYPHON_EFFECT_ADAPTIVE_CAPTURE_COST",
            regional_replay_capture,
            "regional replay capture",
        );
        let shared_capture_dedup = qualify("TYPHON_EFFECT_SHARED_CAPTURE_DEDUP", true, "");
        let shared_blur_dedup = qualify(
            "TYPHON_EFFECT_SHARED_BLUR_DEDUP",
            shared_capture_dedup,
            "shared capture",
        );
        let whole_chain_dedup = qualify(
            "TYPHON_EFFECT_WHOLE_CHAIN_DEDUP",
            shared_blur_dedup,
            "shared blur",
        );
        let adaptive_graph_resources = qualify(
            "TYPHON_EFFECT_ADAPTIVE_GRAPH_RESOURCES",
            shared_capture_dedup,
            "shared capture",
        );
        let selective_resource_admission = qualify(
            "TYPHON_EFFECT_SELECTIVE_RESOURCE_ADMISSION",
            adaptive_graph_resources,
            "adaptive graph resources",
        );
        let graph_eviction_forecast = qualify("TYPHON_EFFECT_GRAPH_EVICTION_FORECAST", true, "");
        let cost_aware_eviction = qualify(
            "TYPHON_EFFECT_COST_AWARE_EVICTION",
            graph_eviction_forecast,
            "graph eviction forecast",
        );
        let gpu_aware_residency = qualify(
            "TYPHON_EFFECT_GPU_AWARE_RESIDENCY",
            gpu_timing,
            "GPU timing",
        );
        let opportunity_gpu_residency = qualify(
            "TYPHON_EFFECT_OPPORTUNITY_GPU_RESIDENCY",
            gpu_aware_residency,
            "GPU-aware residency",
        );
        let adaptive_texture_formats = qualify("TYPHON_EFFECT_ADAPTIVE_TEXTURE_FORMATS", true, "");
        let physical_plan_memo = qualify("TYPHON_EFFECT_PHYSICAL_PLAN_MEMO", true, "");
        let incremental_sharing_plan = qualify(
            "TYPHON_EFFECT_INCREMENTAL_SHARING_PLAN",
            physical_plan_memo && shared_capture_dedup,
            "physical plan memo and shared capture",
        );
        let unified_physical_plan = qualify(
            "TYPHON_EFFECT_UNIFIED_PHYSICAL_PLAN",
            physical_plan_memo,
            "physical plan memo",
        );
        let incremental_resource_admission = qualify(
            "TYPHON_EFFECT_INCREMENTAL_RESOURCE_ADMISSION",
            physical_plan_memo && selective_resource_admission,
            "physical plan memo and selective admission",
        );
        let adaptive_admission_cost = qualify(
            "TYPHON_EFFECT_ADAPTIVE_ADMISSION_COST",
            selective_resource_admission && gpu_timing && gpu_cost_model,
            "selective admission and GPU timing/cost model",
        );
        let opportunity_admission_cost = qualify(
            "TYPHON_EFFECT_OPPORTUNITY_ADMISSION_COST",
            adaptive_admission_cost,
            "adaptive admission cost",
        );
        // A requested stricter residency guard must not silently disappear
        // and thereby give P26 authority it would not otherwise have.
        let residency_requested = requested("TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION");
        let capture_aware_admission_cost = qualify(
            "TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST",
            adaptive_admission_cost
                && incremental_resource_admission
                && requested("TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION")
                && (!residency_requested || whole_chain_dedup),
            "adaptive cost, incremental admission, pressure guard and requested residency prerequisites",
        );
        let pressure_aware_admission = qualify(
            "TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION",
            capture_aware_admission_cost,
            "guarded capture-aware ranking",
        );
        let residency_aware_admission = qualify(
            "TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION",
            pressure_aware_admission && whole_chain_dedup,
            "pressure guard and whole-chain dedup",
        );
        let incremental_residency_forecast = qualify(
            "TYPHON_EFFECT_INCREMENTAL_RESIDENCY_FORECAST",
            residency_aware_admission && physical_plan_memo,
            "residency guard and physical plan memo",
        );
        let lazy_residency_forecast = qualify(
            "TYPHON_EFFECT_LAZY_RESIDENCY_FORECAST",
            residency_aware_admission,
            "residency guard",
        );
        let policy_residency_forecast = qualify(
            "TYPHON_EFFECT_POLICY_RESIDENCY_FORECAST",
            residency_aware_admission && graph_eviction_forecast,
            "residency admission and graph eviction forecast",
        );
        Self {
            regional_retained_damage,
            regional_replay_capture,
            adaptive_capture_cost,
            shared_capture_dedup,
            shared_blur_dedup,
            whole_chain_dedup,
            adaptive_graph_resources,
            selective_resource_admission,
            graph_eviction_forecast,
            cost_aware_eviction,
            gpu_aware_residency,
            opportunity_gpu_residency,
            adaptive_texture_formats,
            physical_plan_memo,
            incremental_sharing_plan,
            unified_physical_plan,
            incremental_resource_admission,
            adaptive_admission_cost,
            opportunity_admission_cost,
            capture_aware_admission_cost,
            pressure_aware_admission,
            residency_aware_admission,
            incremental_residency_forecast,
            lazy_residency_forecast,
            policy_residency_forecast,
        }
    }

    // Conservative profile chosen from repeated headless GLES and CPU A/B.
    // This is not permission to bypass a per-frame proof or hard budget.
    fn qualified_default(name: &str) -> bool {
        matches!(
            name,
            "TYPHON_EFFECT_REGIONAL_REPLAY_CAPTURE"
                | "TYPHON_EFFECT_ADAPTIVE_CAPTURE_COST"
                | "TYPHON_EFFECT_SHARED_CAPTURE_DEDUP"
                | "TYPHON_EFFECT_SHARED_BLUR_DEDUP"
                | "TYPHON_EFFECT_WHOLE_CHAIN_DEDUP"
                | "TYPHON_EFFECT_ADAPTIVE_GRAPH_RESOURCES"
                | "TYPHON_EFFECT_SELECTIVE_RESOURCE_ADMISSION"
                | "TYPHON_EFFECT_GRAPH_EVICTION_FORECAST"
                | "TYPHON_EFFECT_COST_AWARE_EVICTION"
                | "TYPHON_EFFECT_ADAPTIVE_TEXTURE_FORMATS"
                | "TYPHON_EFFECT_PHYSICAL_PLAN_MEMO"
                | "TYPHON_EFFECT_INCREMENTAL_RESOURCE_ADMISSION"
        )
    }

    fn profile_requested(qualified: bool, name: &str, value: Option<&std::ffi::OsStr>) -> bool {
        value.map_or(qualified && Self::qualified_default(name), |v| v == "1")
    }

    fn profile_request_with_subsystems(
        qualified: bool,
        name: &str,
        lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> bool {
        let explicit = lookup(name);
        if name == "TYPHON_EFFECT_POLICY_RESIDENCY_FORECAST" && explicit.is_none() {
            let requested =
                |flag: &str| Self::profile_requested(qualified, flag, lookup(flag).as_deref());
            // Never implicitly enable a parent or replace the LRU path
            // when completion-aware reuse is requested.
            return qualified
                && requested("TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION")
                && requested("TYPHON_EFFECT_GRAPH_EVICTION_FORECAST")
                && !requested("TYPHON_EFFECT_GPU_AWARE_RESIDENCY");
        }
        Self::profile_requested(qualified, name, explicit.as_deref())
    }

    fn from_environment() -> Self {
        let profile = std::env::var_os("TYPHON_EFFECT_PROFILE");
        // Existing headless fixtures explicitly exercise baseline policies.
        // Native builds use the qualified profile; tests can opt in through
        // the same resolver or TYPHON_EFFECT_PROFILE=qualified.
        let qualified = match profile.as_deref() {
            None => !cfg!(test),
            Some(v) if v == "qualified" => true,
            Some(v) if v == "off" => false,
            Some(_) => {
                eprintln!(
                    "typhon effect: event=effect_policy_disabled flag=TYPHON_EFFECT_PROFILE missing=valid-profile"
                );
                false
            }
        };
        Self::resolve(
            |name| {
                Self::profile_request_with_subsystems(qualified, name, |flag| {
                    std::env::var_os(flag)
                })
            },
            |name, reason| {
                eprintln!(
                    "typhon effect: event=effect_policy_disabled flag={name} missing={reason}"
                )
            },
        )
    }
}

/// Persistent effect execution state. The renderer supplies the GL context so
/// this owner never hides context lifetime or makes GL calls globally.
pub(in crate::egl_renderer) struct EffectRuntime {
    pub(in crate::egl_renderer) capture_program: GlProgram,
    pub(in crate::egl_renderer) capture_copy_program: GlProgram,
    capture_uniform_locations: HashMap<String, Option<glow::UniformLocation>>,
    capture_copy_uniform_locations: HashMap<String, Option<glow::UniformLocation>>,
    pub(in crate::egl_renderer) effect_resources: EffectGlResourceCache,
    pub(in crate::egl_renderer) effect_registry: EffectRegistry,
    pub(in crate::egl_renderer) effect_registry_generation: u64,
    pub(in crate::egl_renderer) failed_effect_generation: Option<u64>,
    pub(in crate::egl_renderer) effect_shaders: ShaderProgramCache,
    pub(in crate::egl_renderer) shader_overrides: super::shader_cache::ShaderOverrides,
    effect_quad: Option<(GlVertexArray, GlBuffer)>,
    pub(in crate::egl_renderer) effect_trace: EffectExecutionTrace,
    pub(in crate::egl_renderer) effect_gpu_profiler: EffectGpuProfiler,
    pub(in crate::egl_renderer) precomputed_window_blur_policy: PrecomputedWindowBlurPolicy,
    pub(in crate::egl_renderer) terminal_blur_fusion_policy: TerminalBlurFusionPolicy,
    pub(in crate::egl_renderer) checkpoint_dependency_pruning_policy:
        CheckpointDependencyPruningPolicy,
    pub(in crate::egl_renderer) canonical_blur_semantics_policy: CanonicalBlurSemanticsPolicy,
    pub(in crate::egl_renderer) regional_retained_damage: bool,
    pub(in crate::egl_renderer) regional_replay_capture: bool,
    pub(in crate::egl_renderer) adaptive_capture_cost: bool,
    pub(in crate::egl_renderer) shared_capture_dedup: bool,
    pub(in crate::egl_renderer) shared_blur_dedup: bool,
    pub(in crate::egl_renderer) whole_chain_dedup: bool,
    pub(in crate::egl_renderer) adaptive_graph_resources: bool,
    pub(in crate::egl_renderer) selective_resource_admission: bool,
    pub(in crate::egl_renderer) graph_eviction_forecast: bool,
    pub(in crate::egl_renderer) cost_aware_eviction: bool,
    pub(in crate::egl_renderer) gpu_aware_residency: bool,
    pub(in crate::egl_renderer) opportunity_gpu_residency: bool,
    pub(in crate::egl_renderer) adaptive_texture_formats: bool,
    pub(in crate::egl_renderer) physical_plan_memo: bool,
    pub(in crate::egl_renderer) incremental_sharing_plan: bool,
    pub(in crate::egl_renderer) unified_physical_plan: bool,
    pub(in crate::egl_renderer) incremental_resource_admission: bool,
    pub(in crate::egl_renderer) adaptive_admission_cost: bool,
    pub(in crate::egl_renderer) opportunity_admission_cost: bool,
    pub(in crate::egl_renderer) capture_aware_admission_cost: bool,
    pub(in crate::egl_renderer) pressure_aware_admission: bool,
    pub(in crate::egl_renderer) residency_aware_admission: bool,
    pub(in crate::egl_renderer) incremental_residency_forecast: bool,
    pub(in crate::egl_renderer) lazy_residency_forecast: bool,
    pub(in crate::egl_renderer) policy_residency_forecast: bool,
    effect_clock_start: Instant,
    pub(in crate::egl_renderer) effect_time_seconds: f32,
    pub(in crate::egl_renderer) effect_delta_seconds: f32,
    pub(in crate::egl_renderer) effect_output_scale: f32,
    pub(in crate::egl_renderer) capture_in_progress: bool,
    /// Retained output decisions for the frame graph being planned.
    pub(in crate::egl_renderer) retained_output_plan: Option<super::RetainedOutputPlan>,
    /// Shell blur consumers (id, signature) the previous frame drew from the
    /// shared below-window backdrop; empty when it used another path.
    pub(in crate::egl_renderer) shell_backdrop_consumers:
        Vec<(oblivion_one::effects::EffectInstanceId, u64)>,
    #[cfg(test)]
    pub(in crate::egl_renderer) fail_next_dependency_free_replay_capture: bool,
}

/// Programs allocated before scene geometry, preserving renderer initialization
/// order. Consumed once when the persistent runtime is assembled.
pub(in crate::egl_renderer) struct EffectRuntimePrograms {
    capture: GlProgram,
    copy: GlProgram,
}

impl EffectRuntimePrograms {
    pub(in crate::egl_renderer) fn initialize_uniforms(&self, gl: &glow::Context) {
        unsafe {
            gl.use_program(Some(self.capture));
            if let Some(location) = gl.get_uniform_location(self.capture, "u_texture") {
                gl.uniform_1_i32(Some(&location), 0);
            }
            if let Some(location) = gl.get_uniform_location(self.capture, "u_opacity") {
                gl.uniform_1_f32(Some(&location), 1.0);
            }
            gl.use_program(Some(self.copy));
            if let Some(location) = gl.get_uniform_location(self.copy, "u_output_texture") {
                gl.uniform_1_i32(Some(&location), 0);
            }
        }
    }
}

/// The screenshot path restores only transient effect state. GPU pools,
/// programs, shader caches, profilers, and registries remain authoritative.
#[derive(Clone, Copy)]
pub(in crate::egl_renderer) struct EffectRuntimeCaptureSnapshot {
    failed_effect_generation: Option<u64>,
    effect_trace: EffectExecutionTrace,
    effect_time_seconds: f32,
    effect_delta_seconds: f32,
    effect_output_scale: f32,
    capture_in_progress: bool,
}

impl EffectRuntimeCaptureSnapshot {
    pub(in crate::egl_renderer) fn take(runtime: &EffectRuntime) -> Self {
        Self {
            failed_effect_generation: runtime.failed_effect_generation,
            effect_trace: runtime.effect_trace,
            effect_time_seconds: runtime.effect_time_seconds,
            effect_delta_seconds: runtime.effect_delta_seconds,
            effect_output_scale: runtime.effect_output_scale,
            capture_in_progress: runtime.capture_in_progress,
        }
    }

    pub(in crate::egl_renderer) fn restore(self, runtime: &mut EffectRuntime) {
        runtime.failed_effect_generation = self.failed_effect_generation;
        runtime.effect_trace = self.effect_trace;
        runtime.effect_time_seconds = self.effect_time_seconds;
        runtime.effect_delta_seconds = self.effect_delta_seconds;
        runtime.effect_output_scale = self.effect_output_scale;
        runtime.capture_in_progress = self.capture_in_progress;
    }
}

impl EffectRuntime {
    pub(in crate::egl_renderer) fn create_programs(
        gl: &glow::Context,
    ) -> RendererResult<EffectRuntimePrograms> {
        Ok(EffectRuntimePrograms {
            capture: program::create_capture_program(gl)?,
            copy: create_capture_copy_program(gl)?,
        })
    }

    pub(in crate::egl_renderer) fn new(
        gl: &glow::Context,
        egl: &EglInstance,
        programs: EffectRuntimePrograms,
    ) -> RendererResult<Self> {
        let mut effect_shaders = ShaderProgramCache::new(builtin_shader_program_count())
            .expect("built-in shader cache capacity is non-zero");
        effect_shaders.prewarm_builtins(gl)?;
        let effect_gpu_profiler = EffectGpuProfiler::new(gl, |name| {
            egl.get_proc_address(name)
                .map(|symbol| symbol as *const c_void)
        });
        let effect_resources =
            EffectGlResourceCache::with_budget_config(EffectResourceBudgetConfig::from_env())?;
        let precomputed_window_blur_policy = PrecomputedWindowBlurPolicy::from_environment();
        let terminal_blur_fusion_policy = TerminalBlurFusionPolicy::from_environment();
        let checkpoint_dependency_pruning_policy =
            CheckpointDependencyPruningPolicy::from_environment();
        let canonical_blur_semantics_policy = CanonicalBlurSemanticsPolicy::from_environment();

        let startup = EffectStartupPolicies::from_environment();

        Ok(Self {
            capture_program: programs.capture,
            capture_copy_program: programs.copy,
            capture_uniform_locations: HashMap::new(),
            capture_copy_uniform_locations: HashMap::new(),
            effect_resources,
            effect_registry: EffectRegistry::with_builtin_background_blur(),
            effect_registry_generation: 1,
            failed_effect_generation: None,
            effect_shaders,
            shader_overrides: super::shader_cache::ShaderOverrides::from_environment(),
            effect_quad: None,
            effect_trace: EffectExecutionTrace::new(None, None, None, None),
            effect_gpu_profiler,
            precomputed_window_blur_policy,
            terminal_blur_fusion_policy,
            checkpoint_dependency_pruning_policy,
            canonical_blur_semantics_policy,
            regional_retained_damage: startup.regional_retained_damage,
            regional_replay_capture: startup.regional_replay_capture,
            adaptive_capture_cost: startup.adaptive_capture_cost,
            shared_capture_dedup: startup.shared_capture_dedup,
            shared_blur_dedup: startup.shared_blur_dedup,
            whole_chain_dedup: startup.whole_chain_dedup,
            adaptive_graph_resources: startup.adaptive_graph_resources,
            selective_resource_admission: startup.selective_resource_admission,
            graph_eviction_forecast: startup.graph_eviction_forecast,
            cost_aware_eviction: startup.cost_aware_eviction,
            gpu_aware_residency: startup.gpu_aware_residency,
            opportunity_gpu_residency: startup.opportunity_gpu_residency,
            adaptive_texture_formats: startup.adaptive_texture_formats,
            physical_plan_memo: startup.physical_plan_memo,
            incremental_sharing_plan: startup.incremental_sharing_plan,
            unified_physical_plan: startup.unified_physical_plan,
            incremental_resource_admission: startup.incremental_resource_admission,
            adaptive_admission_cost: startup.adaptive_admission_cost,
            opportunity_admission_cost: startup.opportunity_admission_cost,
            capture_aware_admission_cost: startup.capture_aware_admission_cost,
            pressure_aware_admission: startup.pressure_aware_admission,
            residency_aware_admission: startup.residency_aware_admission,
            incremental_residency_forecast: startup.incremental_residency_forecast,
            lazy_residency_forecast: startup.lazy_residency_forecast,
            policy_residency_forecast: startup.policy_residency_forecast,
            effect_clock_start: Instant::now(),
            effect_time_seconds: 0.0,
            effect_delta_seconds: 0.0,
            effect_output_scale: 1.0,
            capture_in_progress: false,
            retained_output_plan: None,
            shell_backdrop_consumers: Vec::new(),
            #[cfg(test)]
            fail_next_dependency_free_replay_capture: false,
        })
    }

    #[cfg(test)]
    pub(in crate::egl_renderer) fn apply_qualified_profile_for_test(&mut self) {
        let startup = EffectStartupPolicies::resolve(
            EffectStartupPolicies::qualified_default,
            |name, reason| panic!("invalid qualified profile: {name}: {reason}"),
        );
        self.regional_retained_damage = startup.regional_retained_damage;
        self.regional_replay_capture = startup.regional_replay_capture;
        self.adaptive_capture_cost = startup.adaptive_capture_cost;
        self.shared_capture_dedup = startup.shared_capture_dedup;
        self.shared_blur_dedup = startup.shared_blur_dedup;
        self.whole_chain_dedup = startup.whole_chain_dedup;
        self.adaptive_graph_resources = startup.adaptive_graph_resources;
        self.selective_resource_admission = startup.selective_resource_admission;
        self.graph_eviction_forecast = startup.graph_eviction_forecast;
        self.cost_aware_eviction = startup.cost_aware_eviction;
        self.gpu_aware_residency = startup.gpu_aware_residency;
        self.opportunity_gpu_residency = startup.opportunity_gpu_residency;
        self.adaptive_texture_formats = startup.adaptive_texture_formats;
        self.physical_plan_memo = startup.physical_plan_memo;
        self.incremental_sharing_plan = startup.incremental_sharing_plan;
        self.unified_physical_plan = startup.unified_physical_plan;
        self.incremental_resource_admission = startup.incremental_resource_admission;
        self.adaptive_admission_cost = startup.adaptive_admission_cost;
        self.opportunity_admission_cost = startup.opportunity_admission_cost;
        self.capture_aware_admission_cost = startup.capture_aware_admission_cost;
        self.pressure_aware_admission = startup.pressure_aware_admission;
        self.residency_aware_admission = startup.residency_aware_admission;
        self.incremental_residency_forecast = startup.incremental_residency_forecast;
        self.lazy_residency_forecast = startup.lazy_residency_forecast;
        self.policy_residency_forecast = startup.policy_residency_forecast;
    }

    pub(in crate::egl_renderer) fn capture_uniform_location(
        &mut self,
        gl: &glow::Context,
        name: &str,
    ) -> Option<glow::UniformLocation> {
        if let Some(location) = self.capture_uniform_locations.get(name) {
            return *location;
        }
        let location = unsafe { gl.get_uniform_location(self.capture_program, name) };
        self.capture_uniform_locations
            .insert(name.to_owned(), location);
        location
    }

    pub(in crate::egl_renderer) fn capture_copy_uniform_location(
        &mut self,
        gl: &glow::Context,
        name: &str,
    ) -> Option<glow::UniformLocation> {
        if let Some(location) = self.capture_copy_uniform_locations.get(name) {
            return *location;
        }
        let location = unsafe { gl.get_uniform_location(self.capture_copy_program, name) };
        self.capture_copy_uniform_locations
            .insert(name.to_owned(), location);
        location
    }

    pub(in crate::egl_renderer) fn ensure_effect_quad(
        &mut self,
        gl: &glow::Context,
    ) -> RendererResult<(GlVertexArray, GlBuffer)> {
        if let Some(quad) = self.effect_quad {
            return Ok(quad);
        }
        let vertex_array = unsafe { gl.create_vertex_array().map_err(io::Error::other)? };
        let vertex_buffer = unsafe { gl.create_buffer().map_err(io::Error::other)? };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::VertexArrayObject,
            None,
        );
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::GlBufferObject,
            None,
        );
        let vertices: [f32; 24] = [
            -1.0, -1.0, 0.0, 1.0, 1.0, -1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, -1.0, -1.0, 0.0, 1.0,
            1.0, 1.0, 1.0, 0.0, -1.0, 1.0, 0.0, 0.0,
        ];
        unsafe {
            gl.bind_vertex_array(Some(vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertex_buffer));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck::cast_slice(&vertices),
                glow::STATIC_DRAW,
            );
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 16, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 16, 8);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_vertex_array(None);
        }
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::UploadBufferBacking,
            Some(24 * std::mem::size_of::<f32>() as u64),
        );
        self.effect_quad = Some((vertex_array, vertex_buffer));
        Ok((vertex_array, vertex_buffer))
    }

    pub(in crate::egl_renderer) fn destroy_persistent_resources(&mut self, gl: &glow::Context) {
        self.effect_gpu_profiler.destroy(gl);
        self.effect_shaders.clear(gl);
        self.effect_resources.destroy(gl);
        if let Some((vertex_array, vertex_buffer)) = self.effect_quad.take() {
            unsafe {
                gl.delete_buffer(vertex_buffer);
                gl.delete_vertex_array(vertex_array);
            }
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::GlBufferObject,
                None,
            );
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::VertexArrayObject,
                None,
            );
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::UploadBufferBacking,
                Some(24 * std::mem::size_of::<f32>() as u64),
            );
        }
    }

    pub(in crate::egl_renderer) fn destroy_programs(&mut self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.capture_program);
            gl.delete_program(self.capture_copy_program);
        }
        for _ in 0..2 {
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ShaderProgram,
                None,
            );
        }
    }

    pub(in crate::egl_renderer) fn effect_clock_elapsed_seconds(&self) -> f32 {
        self.effect_clock_start.elapsed().as_secs_f32()
    }
}

impl EffectRuntime {
    pub(in crate::egl_renderer) fn set_registry(&mut self, registry: EffectRegistry) {
        self.effect_registry = registry;
        self.effect_registry_generation = self.effect_registry_generation.saturating_add(1);
        self.failed_effect_generation = None;
    }

    pub(in crate::egl_renderer) fn publish_registry_generation(
        &mut self,
        gl: &glow::Context,
        generation: EffectRegistryGeneration,
    ) -> Result<(), RegistryReloadError> {
        let capacity = shader_cache_capacity_for_custom_shaders(generation.shaders.len())
            .expect("validated shader generation size fits cache capacity");
        let mut next_shaders =
            ShaderProgramCache::new(capacity).expect("shader cache capacity is non-zero");
        let compile_result = (|| {
            next_shaders.prewarm_builtins(gl).map_err(|error| {
                RegistryReloadError::ShaderCompile {
                    module: oblivion_one::effects::ShaderModuleId::new(
                        oblivion_one::effects::INTERNAL_EFFECT_SHADER_MODULE_DOWNSAMPLE,
                    )
                    .expect("builtin shader ids are non-zero"),
                    log: error.to_string(),
                }
            })?;
            for shader in generation.shaders.values() {
                next_shaders
                    .prewarm_trusted_custom(gl, shader)
                    .map_err(|error| RegistryReloadError::ShaderCompile {
                        module: shader.module,
                        log: error.to_string(),
                    })?;
            }
            Ok::<(), RegistryReloadError>(())
        })();
        if let Err(error) = compile_result {
            next_shaders.clear(gl);
            return Err(error);
        }
        self.effect_shaders.clear(gl);
        self.effect_shaders = next_shaders;
        self.effect_registry = generation.registry;
        self.effect_registry_generation = generation.generation;
        self.failed_effect_generation = None;
        Ok(())
    }

    pub(in crate::egl_renderer) fn publish_material_generation(
        &mut self,
        generation: &EffectRegistryGeneration,
    ) {
        self.effect_registry = generation.registry.clone();
        self.effect_registry_generation = generation.generation;
        self.failed_effect_generation = None;
    }
}

#[cfg(test)]
mod startup_policy_tests {
    use super::EffectStartupPolicies;

    #[test]
    fn effect_startup_defaults_and_incomplete_dependencies_are_conservative() {
        let defaults = EffectStartupPolicies::resolve(|_| false, |_, _| panic!("unset flag"));
        assert_eq!(defaults, EffectStartupPolicies::default());
        let mut blocked = 0;
        let invalid = EffectStartupPolicies::resolve(
            |name| {
                matches!(
                    name,
                    "TYPHON_EFFECT_SHARED_BLUR_DEDUP"
                        | "TYPHON_EFFECT_WHOLE_CHAIN_DEDUP"
                        | "TYPHON_EFFECT_INCREMENTAL_RESOURCE_ADMISSION"
                        | "TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST"
                        | "TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION"
                        | "TYPHON_EFFECT_LAZY_RESIDENCY_FORECAST"
                )
            },
            |_, _| blocked += 1,
        );
        assert_eq!(invalid, defaults);
        assert_eq!(blocked, 6);
    }

    #[test]
    fn effect_startup_requires_pressure_guard_without_enabling_it_implicitly() {
        for missing in [
            "TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION",
            "TYPHON_EFFECT_INCREMENTAL_RESOURCE_ADMISSION",
            "TYPHON_EFFECT_PHYSICAL_PLAN_MEMO",
            "TYPHON_EFFECT_GPU_COST_MODEL",
            "TYPHON_EFFECT_GPU_TIMING",
            "TYPHON_EFFECT_WHOLE_CHAIN_DEDUP",
        ] {
            let policies = EffectStartupPolicies::resolve(|name| name != missing, |_, _| {});
            assert!(!policies.capture_aware_admission_cost, "{missing}");
            assert!(!policies.pressure_aware_admission);
            assert!(!policies.residency_aware_admission);
            assert!(!policies.incremental_residency_forecast);
            assert!(!policies.lazy_residency_forecast);
        }
        let policies =
            EffectStartupPolicies::resolve(|_| true, |_, _| panic!("complete configuration"));
        assert!(policies.capture_aware_admission_cost);
        assert!(policies.pressure_aware_admission);
        assert!(policies.residency_aware_admission);
        assert!(policies.incremental_residency_forecast);
        assert!(policies.lazy_residency_forecast);
    }

    #[test]
    fn effect_startup_qualified_profile_is_closed_and_respects_explicit_opt_out() {
        use std::ffi::OsStr;
        let policy =
            EffectStartupPolicies::resolve(EffectStartupPolicies::qualified_default, |_, _| {
                panic!("missing qualified dependency")
            });
        assert_eq!(
            policy.regional_retained_damage, false,
            "regional_retained_damage"
        );
        assert_eq!(
            policy.regional_replay_capture, true,
            "regional_replay_capture"
        );
        assert_eq!(policy.adaptive_capture_cost, true, "adaptive_capture_cost");
        assert_eq!(policy.shared_capture_dedup, true, "shared_capture_dedup");
        assert_eq!(policy.shared_blur_dedup, true, "shared_blur_dedup");
        assert_eq!(policy.whole_chain_dedup, true, "whole_chain_dedup");
        assert_eq!(
            policy.adaptive_graph_resources, true,
            "adaptive_graph_resources"
        );
        assert_eq!(
            policy.selective_resource_admission, true,
            "selective_resource_admission"
        );
        assert!(policy.graph_eviction_forecast);
        assert!(policy.cost_aware_eviction);
        assert_eq!(policy.gpu_aware_residency, false, "gpu_aware_residency");
        assert_eq!(
            policy.adaptive_texture_formats, true,
            "adaptive_texture_formats"
        );
        assert_eq!(policy.physical_plan_memo, true, "physical_plan_memo");
        assert_eq!(
            policy.incremental_sharing_plan, false,
            "incremental_sharing_plan"
        );
        assert_eq!(
            policy.incremental_resource_admission, true,
            "incremental_resource_admission"
        );
        assert_eq!(
            policy.adaptive_admission_cost, false,
            "adaptive_admission_cost"
        );
        assert_eq!(
            policy.capture_aware_admission_cost, false,
            "capture_aware_admission_cost"
        );
        assert_eq!(
            policy.pressure_aware_admission, false,
            "pressure_aware_admission"
        );
        assert_eq!(
            policy.residency_aware_admission, false,
            "residency_aware_admission"
        );
        assert_eq!(
            policy.incremental_residency_forecast, false,
            "incremental_residency_forecast"
        );
        assert_eq!(
            policy.lazy_residency_forecast, false,
            "lazy_residency_forecast"
        );

        let disabled = EffectStartupPolicies::resolve(
            |name| {
                EffectStartupPolicies::profile_requested(
                    true,
                    name,
                    (name == "TYPHON_EFFECT_SHARED_CAPTURE_DEDUP").then_some(OsStr::new("0")),
                )
            },
            |_, _| {},
        );
        assert!(!disabled.shared_capture_dedup);
        assert!(!disabled.shared_blur_dedup);
        assert!(!disabled.whole_chain_dedup);
        assert!(!disabled.adaptive_graph_resources);
        assert!(!disabled.selective_resource_admission);
        assert!(!disabled.incremental_resource_admission);
        assert!(disabled.physical_plan_memo);
        assert!(disabled.adaptive_texture_formats);
        let no_forecast = EffectStartupPolicies::resolve(
            |name| {
                EffectStartupPolicies::profile_requested(
                    true,
                    name,
                    (name == "TYPHON_EFFECT_GRAPH_EVICTION_FORECAST").then_some(OsStr::new("0")),
                )
            },
            |_, _| {},
        );
        assert!(!no_forecast.graph_eviction_forecast);
        assert!(!no_forecast.cost_aware_eviction);
        assert!(no_forecast.physical_plan_memo);

        assert!(!EffectStartupPolicies::profile_requested(
            false,
            "TYPHON_EFFECT_PHYSICAL_PLAN_MEMO",
            None
        ));
        assert!(EffectStartupPolicies::profile_requested(
            false,
            "TYPHON_EFFECT_PHYSICAL_PLAN_MEMO",
            Some(OsStr::new("1"))
        ));
    }

    #[test]
    fn effect_startup_policy_forecast_conditional_default_and_rollback() {
        use std::ffi::OsString;
        const P38: &str = "TYPHON_EFFECT_POLICY_RESIDENCY_FORECAST";
        const P28: &str = "TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION";
        const P18: &str = "TYPHON_EFFECT_GRAPH_EVICTION_FORECAST";
        const P20: &str = "TYPHON_EFFECT_GPU_AWARE_RESIDENCY";
        let parents = [
            (P28, "1"),
            ("TYPHON_EFFECT_GPU_TIMING", "1"),
            ("TYPHON_EFFECT_GPU_COST_MODEL", "1"),
            ("TYPHON_EFFECT_ADAPTIVE_ADMISSION_COST", "1"),
            ("TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST", "1"),
            ("TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION", "1"),
        ];
        for (qualified, override_flag, expected) in [
            (true, None, true),
            (false, None, false),
            (true, Some((P38, "0")), false),
            (true, Some((P18, "0")), false),
            (true, Some((P20, "1")), false),
            (true, Some((P28, "0")), false),
        ] {
            let policies = EffectStartupPolicies::resolve(
                |name| {
                    EffectStartupPolicies::profile_request_with_subsystems(
                        qualified,
                        name,
                        |flag| {
                            override_flag
                                .filter(|(key, _)| *key == flag)
                                .or_else(|| parents.iter().copied().find(|(key, _)| *key == flag))
                                .map(|(_, v)| OsString::from(v))
                        },
                    )
                },
                |_, _| {},
            );
            assert_eq!(policies.policy_residency_forecast, expected);
        }
        let normal = EffectStartupPolicies::resolve(
            |name| EffectStartupPolicies::profile_request_with_subsystems(true, name, |_| None),
            |_, _| {},
        );
        assert!(!normal.policy_residency_forecast);
        assert!(!normal.residency_aware_admission);
        assert!(!normal.gpu_aware_residency);
    }

    #[test]
    fn effect_startup_preserves_independent_optimizations() {
        let policies = EffectStartupPolicies::resolve(
            |name| {
                matches!(
                    name,
                    "TYPHON_EFFECT_PHYSICAL_PLAN_MEMO"
                        | "TYPHON_EFFECT_GRAPH_EVICTION_FORECAST"
                        | "TYPHON_EFFECT_ADAPTIVE_TEXTURE_FORMATS"
                )
            },
            |_, _| panic!("independent flag"),
        );
        assert!(policies.physical_plan_memo);
        assert!(policies.graph_eviction_forecast);
        assert!(policies.adaptive_texture_formats);
        assert!(!policies.shared_capture_dedup);
        assert!(!policies.adaptive_admission_cost);
    }
}
