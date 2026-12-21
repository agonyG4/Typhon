use super::*;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TerminalBoundaryReplay {
    Legacy,
    ProductionCanonicalStaged,
    ProductionCanonicalFused,
    CanonicalLegacyUp2,
    CanonicalStaged,
    FuseUp2AndFragment,
    FuseFragmentAndComposite,
    TerminalQ1Only,
    TerminalQ2Only,
    TerminalQ1Q2,
    CanonicalTerminalQ1Q2,
    KawaseOnlyProbe,
    MaterialOnlyProbe,
    #[allow(dead_code, reason = "Reserved for diagnostic tests")]
    FragmentBoundaryProbe,
    CaptureTerminalStages,
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct DiagnosticTextureCapture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) domain: EffectRect,
    pub(crate) origin: oblivion_one::effects::GraphTextureOrigin,
    pub(crate) pixels: Vec<[f32; 4]>,
}

#[cfg(test)]
pub(crate) struct TerminalBoundaryReplayExecution {
    #[cfg(test)]
    pub(crate) mode: TerminalBoundaryReplay,
    #[cfg(test)]
    pub(crate) capture_passes: rustc_hash::FxHashSet<GraphPassId>,
    #[cfg(test)]
    pub(crate) probe_passes: rustc_hash::FxHashSet<GraphPassId>,
    #[cfg(test)]
    pub(crate) captures: rustc_hash::FxHashMap<GraphPassId, DiagnosticTextureCapture>,
    #[cfg(test)]
    pub(crate) stage_probes:
        rustc_hash::FxHashMap<(GraphPassId, TerminalDiagnosticStage), DiagnosticTextureCapture>,
}

#[cfg(test)]
impl TerminalBoundaryReplayExecution {
    pub(crate) fn new(
        mode: TerminalBoundaryReplay,
        capture_passes: impl IntoIterator<Item = GraphPassId>,
        probe_passes: impl IntoIterator<Item = GraphPassId>,
    ) -> Self {
        Self {
            mode,
            capture_passes: capture_passes.into_iter().collect(),
            probe_passes: probe_passes.into_iter().collect(),
            captures: rustc_hash::FxHashMap::default(),
            stage_probes: rustc_hash::FxHashMap::default(),
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum TerminalDiagnosticStage {
    Up2,
    Up2Q1,
    Up2RawBlueBits,
    Up2RawRedBits,
    Up2RawGreenBits,
    Up2Q1BlueBits,
    Up2Q1RedBits,
    Up2Q1GreenBits,
    FragmentRawBlueBits,
    FragmentRawRedBits,
    FragmentRawGreenBits,
    FragmentQ2BlueBits,
    FragmentQ2RedBits,
    FragmentQ2GreenBits,
    Fragment,
    CanonicalNoiseBits,
}

#[cfg(test)]
#[derive(Clone)]
struct DiagnosticTerminalTail {
    upsample: CompiledRenderPass,
    fragment: CompiledRenderPass,
    composite: CompiledRenderPass,
    retained_input: GraphTextureId,
    upsample_output: GraphTextureId,
    #[allow(dead_code, reason = "Reserved for diagnostic tests")]
    fragment_output: GraphTextureId,
}

#[cfg(test)]
fn diagnostic_terminal_tails(graph: &CompiledFrameGraph) -> Vec<DiagnosticTerminalTail> {
    graph
        .passes
        .windows(3)
        .filter_map(|passes| {
            let [upsample, fragment, composite] = passes else {
                return None;
            };
            if upsample.kind != RenderPassKind::DualKawaseUpsample
                || fragment.kind != RenderPassKind::Fragment
                || composite.kind != RenderPassKind::Composite
            {
                return None;
            }
            Some(DiagnosticTerminalTail {
                upsample: upsample.clone(),
                fragment: fragment.clone(),
                composite: composite.clone(),
                retained_input: *upsample.inputs.first()?,
                upsample_output: upsample.output?,
                fragment_output: fragment.output?,
            })
        })
        .collect()
}

#[cfg(test)]
fn capture_graph_texture(
    renderer: &mut EffectExecutionContext<'_>,
    target: &PooledEffectTexture,
    plan: &oblivion_one::effects::GraphTexturePlan,
    composition_target: crate::egl_renderer::EffectFramebufferTarget,
) -> RendererResult<DiagnosticTextureCapture> {
    let pixels = renderer
        .runtime
        .effect_resources
        .read_effect_texture_rgba_f32(renderer.gl, target, plan.width, plan.height)?;
    renderer.establish_effect_composition_state(composition_target);
    unsafe {
        renderer.gl.viewport(
            0,
            0,
            renderer.scene.current_size.0 as i32,
            renderer.scene.current_size.1 as i32,
        );
        renderer.gl.disable(glow::SCISSOR_TEST);
    }
    Ok(DiagnosticTextureCapture {
        width: plan.width,
        height: plan.height,
        domain: plan.domain,
        origin: plan.origin,
        pixels,
    })
}

#[cfg(test)]
fn crop_full_output_capture(
    pixels: &[[f32; 4]],
    output_size: (u32, u32),
    domain: EffectRect,
) -> DiagnosticTextureCapture {
    assert!(domain.x >= 0 && domain.y >= 0);
    assert!(domain.x as u32 + domain.width <= output_size.0);
    assert!(domain.y as u32 + domain.height <= output_size.1);
    assert_eq!(
        pixels.len(),
        output_size.0 as usize * output_size.1 as usize
    );
    let mut cropped = vec![[0.0; 4]; domain.width as usize * domain.height as usize];
    for local_storage_y in 0..domain.height {
        let logical_output_y = domain.y as u32 + domain.height - 1 - local_storage_y;
        let output_storage_y = output_size.1 - 1 - logical_output_y;
        for x in 0..domain.width {
            let output_x = domain.x as u32 + x;
            cropped[(local_storage_y * domain.width + x) as usize] =
                pixels[(output_storage_y * output_size.0 + output_x) as usize];
        }
    }
    DiagnosticTextureCapture {
        width: domain.width,
        height: domain.height,
        domain,
        origin: oblivion_one::effects::GraphTextureOrigin::BottomLeft,
        pixels: cropped,
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn capture_terminal_stage_probe(
    renderer: &mut EffectExecutionContext<'_>,
    graph: &CompiledFrameGraph,
    textures: &mut rustc_hash::FxHashMap<GraphTextureId, GraphTextureBinding>,
    pass: &CompiledRenderPass,
    targets: EffectExecutionTargets,
    framebuffer_origin: OutputFramebufferOrigin,
    shader: super::pass_exec::DiagnosticFullscreenShader,
    diagnostic_stage: Option<(&EffectNodeKind, &[EffectNodeKind])>,
) -> RendererResult<DiagnosticTextureCapture> {
    let output_id = pass
        .output
        .ok_or_else(|| io::Error::other("terminal diagnostic pass has no output ID"))?;
    let output_size = renderer.scene.current_size;
    let output_domain = EffectRect::new(0, 0, output_size.0, output_size.1)
        .ok_or_else(|| io::Error::other("terminal diagnostic output size is invalid"))?;
    let full_output_damage = EffectRegion::from_rect(output_domain);
    let mut output_plan = graph_texture(graph, output_id)?.clone();
    output_plan.source = GraphTextureSource::Intermediate;
    output_plan.width = output_size.0;
    output_plan.height = output_size.1;
    output_plan.domain = output_domain;
    output_plan.working_space = oblivion_one::effects::EffectWorkingSpace::LinearSrgb;
    output_plan.origin = oblivion_one::effects::GraphTextureOrigin::BottomLeft;
    output_plan.first_use = None;
    output_plan.last_use = None;
    let previous_binding = textures.remove(&output_id);
    let target = match renderer
        .runtime
        .effect_resources
        .acquire_plan(renderer.gl, &output_plan)
    {
        Ok(target) => target,
        Err(error) => {
            if let Some(binding) = previous_binding {
                textures.insert(output_id, binding);
            }
            return Err(error.into());
        }
    };
    textures.insert(output_id, GraphTextureBinding::transient(target));

    let mut diagnostic_pass = pass.clone();
    diagnostic_pass.output = Some(output_id);
    let draw_result = super::pass_exec::execute_fullscreen_pass_diagnostic(
        renderer,
        graph,
        textures,
        &diagnostic_pass,
        targets,
        shader,
        diagnostic_stage,
        Some(&output_plan),
        framebuffer_origin,
        pass.terminal_kawase.is_some()
            || matches!(
                pass.kind,
                RenderPassKind::DualKawaseDownsample | RenderPassKind::DualKawaseUpsample
            ),
        &full_output_damage,
    );
    let capture_result = if draw_result.is_ok() {
        let binding = textures
            .get(&output_id)
            .ok_or_else(|| io::Error::other("terminal diagnostic output was released"))?;
        let full_capture =
            capture_graph_texture(renderer, binding, &output_plan, targets.composition_draw)?;
        let domain = pass.terminal_kawase.as_ref().map_or_else(
            || graph_texture(graph, output_id).map(|plan| plan.domain),
            |terminal| Ok(terminal.virtual_full_resolution.domain),
        )?;
        Ok(crop_full_output_capture(
            &full_capture.pixels,
            output_size,
            domain,
        ))
    } else {
        Err(io::Error::other("terminal stage probe draw failed").into())
    };
    let pooled = textures
        .remove(&output_id)
        .and_then(GraphTextureBinding::into_transient)
        .ok_or_else(|| io::Error::other("terminal diagnostic target ownership was lost"));
    if let Some(binding) = previous_binding {
        textures.insert(output_id, binding);
    }
    let pooled = pooled?;
    let release_result = renderer.runtime.effect_resources.release(pooled);
    draw_result?;
    release_result?;
    capture_result
}

/// Moves a Composite's freshly rendered input into the retained output cache.
/// A texture that was already retained keeps its earlier valid pixels; a new
/// one is valid only where this frame rendered it.
fn retain_composite_input(
    renderer: &mut EffectExecutionContext<'_>,
    candidate: &super::retained::RetainedOutputCandidate,
    textures: &mut rustc_hash::FxHashMap<GraphTextureId, GraphTextureBinding>,
    produced: &mut rustc_hash::FxHashMap<GraphTextureId, EffectRegion>,
) -> RendererResult<()> {
    let Some(binding) = textures.remove(&candidate.texture) else {
        return Ok(());
    };
    let rendered = produced.remove(&candidate.texture).unwrap_or_default();
    let resources = &mut renderer.runtime.effect_resources;
    match binding.ownership() {
        crate::egl_renderer::effects::resources::GraphTextureBindingOwnership::RetainedOutput => {
            let prior = resources
                .retained_effect_output(candidate.instance)
                .map(|(_, valid)| valid.clone())
                .unwrap_or_default();
            // Never let the bounded region coalesce to a bounding box: that
            // would claim pixels this texture never received.
            let valid = if prior.rects().len() + rendered.rects().len() <= MAX_EFFECT_REGION_RECTS {
                prior.union(&rendered)
            } else {
                rendered
            };
            if let Some(texture) = resources.store_retained_effect_output(
                candidate.instance,
                candidate.identity.clone(),
                binding.into_texture(),
                valid,
            )? {
                resources.release(texture)?;
            }
        }
        crate::egl_renderer::effects::resources::GraphTextureBindingOwnership::FrameTransient => {
            if let Some(texture) = resources.store_retained_effect_output(
                candidate.instance,
                candidate.identity.clone(),
                binding.into_texture(),
                rendered,
            )? {
                resources.release(texture)?;
            }
        }
        _ => {
            textures.insert(candidate.texture, binding);
        }
    }
    Ok(())
}

pub(super) fn scene_advance_reason(
    pass: &CompiledRenderPass,
    scene_baseline_authority: SceneBaselineAuthority,
    framebuffer_capture: bool,
) -> Option<&'static str> {
    if scene_baseline_authority == SceneBaselineAuthority::PrecomposedFramebuffer {
        return None;
    }
    if !pass.checkpoint_dependencies.is_empty()
        && matches!(
            pass.kind,
            RenderPassKind::SceneCapture | RenderPassKind::SurfaceCapture
        )
    {
        return Some("checkpoint_dependency");
    }
    (pass.kind == RenderPassKind::SceneCapture && framebuffer_capture)
        .then_some("framebuffer_capture")
}

pub(super) fn scene_replay_work_mode(
    scene_baseline_authority: SceneBaselineAuthority,
    framebuffer_capture: bool,
) -> SceneReplayWorkMode {
    if scene_baseline_authority == SceneBaselineAuthority::PrecomposedFramebuffer
        || framebuffer_capture
    {
        SceneReplayWorkMode::GlobalBaseline
    } else {
        SceneReplayWorkMode::SuffixDemand
    }
}

/// Rects outside the repaint that executed final-output passes write. Overlap
/// with other preserved work is harmless: capture and restore are identity
/// blits into a full-output texture.
pub(super) fn final_output_spill_work(
    graph: &CompiledFrameGraph,
    selection: &EffectExecutionSelection,
    demand: &EffectExecutionDemand,
    repaint_rects: &[OutputRect],
    output_size: (u32, u32),
    scene_baseline_authority: SceneBaselineAuthority,
    debug_config: EffectDebugConfig,
) -> Vec<OutputRect> {
    let mut written = Vec::new();
    for pass in &graph.passes {
        if !selection.executed_passes.contains(&pass.id)
            || !matches!(
                pass.kind,
                RenderPassKind::Composite | RenderPassKind::OutputPostProcess
            )
            || pass
                .output
                .and_then(|output| graph.textures.iter().find(|texture| texture.id == output))
                .is_none_or(|texture| texture.source != GraphTextureSource::Output)
        {
            continue;
        }
        let region = prepare_effect_execution_region(
            graph,
            pass,
            capture_execution_damage(graph, demand, pass, scene_baseline_authority, debug_config),
        )
        .region;
        if region.is_empty() {
            continue;
        }
        match region.bounding_rect() {
            None => written.push(full_output_rect(output_size)),
            Some(_) => written.extend(
                region
                    .rects()
                    .iter()
                    .filter_map(|rect| clipped_output_rect(*rect, output_size)),
            ),
        }
    }
    extra_scene_work(&written, repaint_rects)
}

fn stage_probe(
    renderer: &EffectExecutionContext<'_>,
    framebuffer: Option<glow::Framebuffer>,
    framebuffer_origin: OutputFramebufferOrigin,
    label: impl FnOnce() -> String,
) {
    if !super::retained::scene_trace_stage_probe_active() {
        return;
    }
    super::retained::scene_trace_stage_probe(
        renderer.gl,
        framebuffer,
        renderer.scene.current_size,
        matches!(framebuffer_origin, OutputFramebufferOrigin::BottomLeft),
        &label(),
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_graph_passes_inner(
    renderer: &mut EffectExecutionContext<'_>,
    graph: &CompiledFrameGraph,
    textures: &mut rustc_hash::FxHashMap<GraphTextureId, GraphTextureBinding>,
    targets: EffectExecutionTargets,
    framebuffer_origin: OutputFramebufferOrigin,
    repaint_plan: Option<&crate::egl_renderer::damage::RepaintPlan>,
    explicit_repaint_rects: Option<&[OutputRect]>,
    demand: &EffectExecutionDemand,
    selection: &EffectExecutionSelection,
    debug_config: EffectDebugConfig,
    scene_baseline_authority: SceneBaselineAuthority,
    scene_replay_work_mode_override: Option<SceneReplayWorkMode>,
    graph_scope: Option<super::super::gpu_timing::GraphTimingScope>,
    fusion_plan: &CaptureDownsampleFusionPlan,
    shared_captures: &mut super::shared_capture::SharedCapturePlan,
    ordinary_overlay_rects: &mut Vec<OutputRect>,
    skip_final_scene_replay: bool,
    #[cfg(test)] mut terminal_replay: Option<&mut TerminalBoundaryReplayExecution>,
) -> RendererResult<EffectExecutionStats> {
    let (physical, hit) = if let Some(hit) = shared_captures.physical_lookup_hit() {
        (shared_captures.physical_plan().cloned(), hit)
    } else if let Some(p) = shared_captures.physical_plan() {
        (Some(std::sync::Arc::clone(p)), true)
    } else {
        renderer
            .runtime
            .effect_resources
            .physical_resource_plan(graph, renderer.runtime.physical_plan_memo)
    };
    let releases = physical.as_ref().map_or_else(
        || GraphTextureReleaseSchedule::new(graph),
        |p| p.releases(graph),
    );
    let mut stats = EffectExecutionStats::default();
    stats.physical_plan_memo_hit = hit;
    stats.sharing_topology_memo_hit = shared_captures.topology_hit();
    stats.capture_downsample_fusion_candidates = fusion_plan.candidates;
    stats.capture_downsample_fusion_ineligible = fusion_plan.ineligible;
    let checkpoint_causal_stability =
        checkpoint_causal_stability_plan_for_owners(renderer.scene, renderer.runtime, graph, false);
    #[cfg(any(debug_assertions, test))]
    // Validity belongs to this graph execution and logical texture ID. A
    // pooled physical allocation never carries validity into this map.
    let mut valid_regions = rustc_hash::FxHashMap::<GraphTextureId, EffectRegion>::default();
    let retained_plan = retained_output_plan_for_graph(renderer.runtime, graph);
    let mut retained_produced = rustc_hash::FxHashMap::<GraphTextureId, EffectRegion>::default();
    if let Some(plan) = retained_plan.as_ref() {
        retained_trace(plan, renderer.runtime);
        for candidate in plan
            .candidates
            .iter()
            .filter(|candidate| candidate.hit || candidate.reuse_texture)
        {
            if textures.contains_key(&candidate.texture) {
                continue;
            }
            let Some((texture, _valid)) = renderer
                .runtime
                .effect_resources
                .retained_effect_output(candidate.instance)
            else {
                continue;
            };
            #[cfg(any(debug_assertions, test))]
            if candidate.hit {
                valid_regions.insert(candidate.texture, _valid.clone());
            }
            textures.insert(
                candidate.texture,
                GraphTextureBinding::retained_output(texture.clone()),
            );
        }
    }
    #[cfg(test)]
    let format_diagnostic = terminal_replay.is_some();
    #[cfg(not(test))]
    let format_diagnostic = false;
    let mut fresh_formats = Default::default();
    let compact_formats = if renderer.runtime.adaptive_texture_formats
        && renderer.runtime.canonical_blur_semantics_policy
            == CanonicalBlurSemanticsPolicy::Canonical
        && !renderer.runtime.capture_in_progress
        && repaint_plan.is_some()
        && !format_diagnostic
        && (!renderer.runtime.effect_gpu_profiler.cost_model_enabled()
            || renderer
                .runtime
                .effect_gpu_profiler
                .physical_cost_formats_enabled())
        && super::super::resources::EffectGlResourceCache::supports_scalar_fp16(renderer.gl)
    {
        let full = selection.executed_passes.len() == graph.passes.len()
            && selection
                .executed_passes
                .iter()
                .zip(&graph.passes)
                .all(|(id, p)| *id == p.id);
        let no_bound_intermediates = graph
            .textures
            .iter()
            .filter(|t| t.source == GraphTextureSource::Intermediate)
            .all(|t| !textures.contains_key(&t.id));
        if let Some(plan) = physical.as_ref().filter(|_| {
            full && no_bound_intermediates
                && retained_plan
                    .as_ref()
                    .is_none_or(|p| p.candidates.is_empty())
        }) {
            plan.scalar_formats(|| {
                super::texture_formats::compact_texture_formats(
                    graph,
                    &selection.executed_passes,
                    textures,
                    retained_plan.as_ref(),
                )
            })
        } else {
            fresh_formats = super::texture_formats::compact_texture_formats(
                graph,
                &selection.executed_passes,
                textures,
                retained_plan.as_ref(),
            );
            &fresh_formats
        }
    } else {
        &fresh_formats
    };
    let framebuffer_capture = scene_baseline_authority == SceneBaselineAuthority::ReplayRequired
        && repaint_plan.is_some()
        && debug_config.capture_mode() == EffectDebugCaptureMode::Framebuffer;
    let repaint_rects = if let Some(rects) = explicit_repaint_rects {
        rects
    } else {
        *ordinary_overlay_rects = renderer.begin_effect_repaint(
            repaint_plan.expect("ordinary effect execution needs a repaint plan"),
            framebuffer_origin,
        )?;
        ordinary_overlay_rects.as_slice()
    };
    let scene_work = scene_replay_work_plan(
        repaint_rects,
        graph,
        selection,
        renderer.scene.current_size,
        scene_baseline_authority,
        debug_config,
    );
    let mut scene_work_state = SceneReplayWorkState::new(
        &scene_work,
        scene_replay_work_mode_override.unwrap_or_else(|| {
            scene_replay_work_mode(scene_baseline_authority, framebuffer_capture)
        }),
    );
    let scene_work_rects = &scene_work.baseline_work;
    let output_size = renderer.scene.current_size;
    let reconstruct_internal_scene_work = should_reconstruct_scene_work(
        scene_baseline_authority,
        framebuffer_capture,
        !scene_work.extra_scene_work.is_empty(),
    );
    let mut scene_valid_region = initial_scene_valid_region(scene_baseline_authority, &scene_work);
    let mut effect_valid_regions =
        rustc_hash::FxHashMap::<oblivion_one::effects::EffectInstanceId, EffectRegion>::default();
    // Final output outside the repaint is restored too: the scene above the
    // anchor is replayed only inside the repaint, so a composite there would
    // leave the backdrop without the surfaces above it on screen.
    let mut preserved_work = scene_work.extra_scene_work.clone();
    preserved_work.extend(final_output_spill_work(
        graph,
        selection,
        demand,
        repaint_rects,
        output_size,
        scene_baseline_authority,
        debug_config,
    ));
    let mut scene_work_preservation =
        if !targets.uses_separate_targets() && !preserved_work.is_empty() {
            Some(capture_scene_work_preservation_context(
                renderer,
                output_size,
                framebuffer_origin,
                &preserved_work,
            )?)
        } else {
            None
        };
    let admission_predictor = |pass: &CompiledRenderPass, region: &EffectRegion| {
        if fusion_plan.by_consumer.contains_key(&pass.id)
            || fusion_plan.by_capture.contains_key(&pass.id)
        {
            return None;
        }

        let work = super::super::gpu_timing::CostWork::from_pass(
            graph,
            pass,
            region,
            renderer.runtime.canonical_blur_semantics_policy
                == super::super::CanonicalBlurSemanticsPolicy::Canonical,
        )?;
        renderer
            .runtime
            .effect_gpu_profiler
            .predict_admission_work(graph_scope?, work)
    };
    let admission_cost_enabled = renderer.runtime.adaptive_admission_cost
        && graph_scope.is_some()
        && renderer.runtime.effect_gpu_profiler.cost_model_enabled()
        // Counterfactual admission still uses nominal storage keys. Do not
        // give it authority in a graph with compact physical allocations.
        && compact_formats.is_empty()
        && !format_diagnostic;
    let capture_admission_predictor = |pass: &CompiledRenderPass, _: &EffectRegion| {
        if pass.kind != RenderPassKind::SurfaceCapture
            || fusion_plan.by_capture.contains_key(&pass.id)
        {
            return None;
        }
        let output = graph_texture(graph, pass.output?).ok()?;
        let indices = capture::indices_for_capture(
            &renderer.scene.capture_layers,
            &renderer.scene.capture_visual_groups,
            pass.anchor,
            true,
            pass.visual_group,
            pass.anchor_scope,
        );
        let key = super::capture_exec::target_replay_cost_key(renderer, pass, output, &indices)?;
        renderer
            .runtime
            .effect_gpu_profiler
            .predict_admission_capture(graph_scope?, key)
    };
    let capture_admission_enabled = admission_cost_enabled
        && renderer.runtime.capture_aware_admission_cost
        && renderer
            .runtime
            .effect_gpu_profiler
            .capture_cost_history_enabled();
    let residency_forecast_eligible = renderer.runtime.residency_aware_admission
        && !format_diagnostic
        && compact_formats.is_empty()
        && fusion_plan.by_consumer.is_empty()
        && fusion_plan.by_capture.is_empty()
        && textures.keys().all(|&id| {
            graph_texture(graph, id).is_ok_and(|t| t.source == GraphTextureSource::Output)
        });
    shared_captures.qualify_transient_budget(
        &renderer.runtime.effect_resources,
        graph,
        selection,
        retained_plan.as_ref(),
        physical.as_deref(),
        admission_cost_enabled.then_some(
            &admission_predictor as &dyn Fn(&CompiledRenderPass, &EffectRegion) -> Option<u64>,
        ),
        capture_admission_enabled.then_some(
            &capture_admission_predictor
                as &dyn Fn(&CompiledRenderPass, &EffectRegion) -> Option<u64>,
        ),
        residency_forecast_eligible,
    );
    (
        stats.pressure_admission_checked,
        stats.pressure_admission_rejected,
    ) = shared_captures.pressure_guard_status();
    (
        stats.residency_admission_forecasts,
        stats.residency_admission_rejected,
    ) = shared_captures.residency_guard_status();
    stats.residency_shared_prefix = shared_captures.residency_shared_prefix();
    stats.residency_forecast_bypassed = shared_captures.residency_forecast_bypassed();
    if renderer.runtime.effect_trace.enabled()
        && let Some((base, alternative)) = stats.residency_admission_forecasts
    {
        eprintln!(
            "typhon effect: event=residency_admission_forecast baseline={base:?} alternative={alternative:?} rejected={}",
            stats.residency_admission_rejected
        );
    }
    if renderer.runtime.effect_trace.enabled() && stats.residency_forecast_bypassed {
        eprintln!("typhon effect: event=residency_admission_forecast_bypassed");
    }
    stats.capture_aware_admission_cost_used = shared_captures.capture_cost_ranking_used();
    stats.adaptive_admission_cost_used = shared_captures.adaptive_cost_ranking_used();
    stats.admission_cost_bypassed = shared_captures.admission_cost_bypassed();
    stats.shared_fallback_peak_bytes = shared_captures.fallback_peak_bytes();
    stats.shared_owner_bytes = shared_captures.held_bytes();
    stats.incremental_admission_used = shared_captures.incremental_admission_used();
    (stats.shared_admission_groups, stats.shared_admitted_groups) =
        shared_captures.selective_admission_counts();
    if stats.shared_admission_groups != 0 {
        stats.shared_admitted_owner_bytes = shared_captures.admitted_owner_bytes();
        if renderer.runtime.effect_trace.enabled() {
            eprintln!(
                "typhon effect: event=shared_resource_admission groups={} admitted={} owner_bytes={} admitted_bytes={} fallback_peak={:?} calibrated={} capture_calibrated={} pressure_checked={} pressure_rejected={} cost_bypassed={}",
                stats.shared_admission_groups,
                stats.shared_admitted_groups,
                stats.shared_owner_bytes,
                stats.shared_admitted_owner_bytes,
                stats.shared_fallback_peak_bytes,
                stats.adaptive_admission_cost_used,
                stats.capture_aware_admission_cost_used,
                stats.pressure_admission_checked,
                stats.pressure_admission_rejected,
                stats.admission_cost_bypassed
            );
        }
    }

    stage_probe(
        renderer,
        targets.composition_draw.framebuffer,
        framebuffer_origin,
        || "start".into(),
    );
    let eviction_forecast = renderer.runtime.graph_eviction_forecast
        && renderer
            .runtime
            .effect_resources
            .begin_graph_eviction_forecast(
                graph,
                &selection.executed_passes,
                textures,
                renderer.runtime.cost_aware_eviction,
                compact_formats,
            );
    stats.graph_eviction_forecast_active = eviction_forecast;
    let execution_result = (|| -> RendererResult<EffectExecutionStats> {
        if reconstruct_internal_scene_work {
            renderer.clear_effect_scene_work(
                scene_work_rects,
                framebuffer_origin,
                targets.composition_draw,
            )?;
        }
        let mut scene_cursor = 0;
        #[cfg(test)]
        let diagnostic_tails = if matches!(
            terminal_replay.as_ref().map(|replay| replay.mode),
            Some(
                TerminalBoundaryReplay::FuseUp2AndFragment
                    | TerminalBoundaryReplay::ProductionCanonicalStaged
                    | TerminalBoundaryReplay::CanonicalLegacyUp2
                    | TerminalBoundaryReplay::CanonicalStaged
                    | TerminalBoundaryReplay::FuseFragmentAndComposite
                    | TerminalBoundaryReplay::KawaseOnlyProbe
                    | TerminalBoundaryReplay::MaterialOnlyProbe
            )
        ) {
            diagnostic_terminal_tails(graph)
        } else {
            Vec::new()
        };
        super::pass_counters::record_graph_execution();
        let shared_backdrop_instances = super::pass_counters::shared_backdrop_instances(graph);
        let mut skip_chain_passes = 0usize;
        let whole_chain_enabled = shared_captures.has_whole_chains();
        for (position, pass) in graph.passes.iter().enumerate() {
            if skip_chain_passes != 0 {
                skip_chain_passes -= 1;
                continue;
            }
            if !selection.executed_passes.contains(&pass.id) {
                continue;
            }
            if eviction_forecast {
                renderer
                    .runtime
                    .effect_resources
                    .advance_graph_eviction_forecast(position);
            }
            #[cfg(test)]
            let whole_chain_diagnostic = terminal_replay.is_some();
            #[cfg(not(test))]
            let whole_chain_diagnostic = false;
            if whole_chain_enabled
                && pass.kind == RenderPassKind::SurfaceCapture
                && !whole_chain_diagnostic
                && let Some(reuse) = shared_captures.try_whole_chain(renderer, pass, textures)
            {
                skip_chain_passes = reuse.passes - 1;
                stats.whole_chain_reuses = stats.whole_chain_reuses.saturating_add(1);
                stats.whole_chain_elided_passes =
                    stats.whole_chain_elided_passes.saturating_add(reuse.passes);
                stats.shared_capture_reuses = stats.shared_capture_reuses.saturating_add(1);
                stats.shared_blur_reuses =
                    stats.shared_blur_reuses.saturating_add(reuse.passes - 1);
                stats.shared_capture_saved_pixels = stats
                    .shared_capture_saved_pixels
                    .saturating_add(reuse.capture_pixels);
                stats.shared_blur_saved_pixels = stats
                    .shared_blur_saved_pixels
                    .saturating_add(reuse.blur_pixels);
                #[cfg(any(debug_assertions, test))]
                valid_regions.insert(
                    reuse.output,
                    EffectRegion::from_rect(graph_texture(graph, reuse.output)?.domain),
                );
                if renderer.runtime.effect_trace.enabled() {
                    eprintln!(
                        "typhon effect: event=whole_chain_reuse root={} output={} passes={} capture_pixels={} blur_pixels={}",
                        pass.id.get(),
                        reuse.output.get(),
                        reuse.passes,
                        reuse.capture_pixels,
                        reuse.blur_pixels
                    );
                }
                // Closed-chain proof ensures skipped inputs/outputs have no
                // escaping leases except the newly bound final output.
                continue;
            }
            #[cfg(test)]
            let diagnostic_tail = diagnostic_tails.iter().find(|tail| {
                tail.upsample.id == pass.id
                    || tail.fragment.id == pass.id
                    || tail.composite.id == pass.id
            });
            #[cfg(test)]
            let skip_for_boundary_replay = match (
                terminal_replay.as_ref().map(|replay| replay.mode),
                diagnostic_tail,
            ) {
                (Some(TerminalBoundaryReplay::FuseUp2AndFragment), Some(tail)) => {
                    tail.upsample.id == pass.id
                }
                (Some(TerminalBoundaryReplay::FuseFragmentAndComposite), Some(tail)) => {
                    tail.fragment.id == pass.id
                }
                _ => false,
            };
            #[cfg(test)]
            if skip_for_boundary_replay {
                // The removed logical pass has one input and one output. Keep
                // any input whose compiler lifetime ends here alive for the
                // next physical pass; final session cleanup releases it.
                continue;
            }

            #[cfg(test)]
            let mut diagnostic_pass = None;
            #[cfg(test)]
            if let Some(tail) = diagnostic_tail {
                let mode = terminal_replay.as_ref().map(|replay| replay.mode);
                match mode {
                    Some(TerminalBoundaryReplay::FuseUp2AndFragment)
                        if tail.fragment.id == pass.id =>
                    {
                        let mut physical = pass.clone();
                        physical.inputs[0] = tail.retained_input;
                        physical.blur_radius = tail.upsample.blur_radius;
                        diagnostic_pass = Some(physical);
                    }
                    Some(TerminalBoundaryReplay::FuseFragmentAndComposite)
                        if tail.composite.id == pass.id =>
                    {
                        let mut physical = pass.clone();
                        physical.inputs[0] = tail.upsample_output;
                        diagnostic_pass = Some(physical);
                    }
                    _ => {}
                }
            }
            #[cfg(test)]
            let physical_pass = diagnostic_pass.as_ref().unwrap_or(pass);
            #[cfg(not(test))]
            let physical_pass = pass;
            let execution_damage = prepare_effect_execution_region(
                graph,
                pass,
                capture_execution_damage(
                    graph,
                    demand,
                    pass,
                    scene_baseline_authority,
                    debug_config,
                ),
            );
            let capture_plan = checkpoint_capture_execution_plan_for_pass(
                renderer,
                pass,
                scene_baseline_authority,
                debug_config,
            );
            if renderer.runtime.effect_trace.enabled() {
                renderer.runtime.effect_trace.execution_region(
                    pass,
                    execution_damage.input_rect_count,
                    execution_damage.region.rects().len(),
                    execution_damage.duplicate_rects_removed,
                    execution_damage.overlap_fragments_generated,
                    execution_damage.fallback,
                );
                if let Some((input_rect_count, clip_rect_count)) = pass.visible_clip_fallback {
                    renderer.runtime.effect_trace.visible_clip_fallback(
                        pass,
                        input_rect_count,
                        clip_rect_count,
                    );
                }
                let is_final_output_pass = matches!(
                    pass.kind,
                    RenderPassKind::Composite | RenderPassKind::OutputPostProcess
                );
                for fallback in demand.visible_clip_fallbacks().iter().filter(|fallback| {
                    fallback.instance == pass.instance
                        && (fallback.pass == Some(pass.id)
                            || (fallback.pass.is_none() && is_final_output_pass))
                }) {
                    renderer.runtime.effect_trace.visible_clip_fallback(
                        pass,
                        fallback.input_rect_count,
                        fallback.clip_rect_count,
                    );
                }
                renderer.runtime.effect_trace.pass_boundary(
                    "begin",
                    pass,
                    graph,
                    textures,
                    pass_trace_summary(
                        renderer,
                        graph,
                        pass,
                        demand,
                        &execution_damage.region,
                        scene_work_rects,
                        framebuffer_origin,
                        scene_baseline_authority,
                        debug_config,
                        capture_plan,
                    ),
                );
            }
            if renderer.runtime.effect_trace.enabled() {
                renderer.runtime.effect_trace.pass_boundary(
                    "resources_begin",
                    pass,
                    graph,
                    textures,
                    pass_trace_summary(
                        renderer,
                        graph,
                        pass,
                        demand,
                        &execution_damage.region,
                        scene_work_rects,
                        framebuffer_origin,
                        scene_baseline_authority,
                        debug_config,
                        capture_plan,
                    ),
                );
            }
            #[cfg(test)]
            let diagnostic = terminal_replay.is_some();
            #[cfg(not(test))]
            let diagnostic = false;
            if shared_captures.is_active()
                && !diagnostic
                && !fusion_plan.by_capture.contains_key(&pass.id)
                && !fusion_plan.by_consumer.contains_key(&pass.id)
                && let Some(reuse) = shared_captures.try_alias(renderer, pass, textures)
            {
                let pixels = reuse.pixels;
                if reuse.blur {
                    stats.shared_blur_reuses = stats.shared_blur_reuses.saturating_add(1);
                    stats.shared_blur_saved_pixels =
                        stats.shared_blur_saved_pixels.saturating_add(pixels);
                } else {
                    stats.shared_capture_reuses = stats.shared_capture_reuses.saturating_add(1);
                    stats.shared_capture_saved_pixels =
                        stats.shared_capture_saved_pixels.saturating_add(pixels);
                }
                #[cfg(any(debug_assertions, test))]
                {
                    let id = pass.output.expect("shared capture output");
                    let plan = graph_texture(graph, id)?;
                    valid_regions.insert(id, EffectRegion::from_rect(plan.domain));
                }
                if renderer.runtime.effect_trace.enabled() {
                    eprintln!(
                        "typhon effect: event={} pass={} instance={} pixels={pixels}",
                        if reuse.blur {
                            "shared_blur_reuse"
                        } else {
                            "shared_capture_reuse"
                        },
                        pass.id.get(),
                        pass.instance.get()
                    );
                }
                releases.release_unheld(
                    &mut renderer.runtime.effect_resources,
                    pass.id,
                    textures,
                    |id| shared_captures.holds(id),
                )?;
                shared_captures.release_ended(
                    pass.id,
                    &mut renderer.runtime.effect_resources,
                    textures,
                )?;
                continue;
            }
            let resource_result = ensure_pass_textures(
                renderer,
                graph,
                physical_pass,
                textures,
                &mut stats,
                compact_formats,
            );
            if renderer.runtime.effect_trace.enabled() {
                renderer.runtime.effect_trace.pass_boundary(
                    "resources_end",
                    pass,
                    graph,
                    textures,
                    pass_trace_summary(
                        renderer,
                        graph,
                        pass,
                        demand,
                        &execution_damage.region,
                        scene_work_rects,
                        framebuffer_origin,
                        scene_baseline_authority,
                        debug_config,
                        capture_plan,
                    ),
                );
            }
            resource_result?;
            if let Some(scene_advance_reason) =
                scene_advance_reason(pass, scene_baseline_authority, framebuffer_capture)
            {
                let (draw_end, _) = composition_range_with_metadata(
                    &renderer.scene.commands,
                    &renderer.scene.capture_layers,
                    &renderer.scene.capture_visual_groups,
                    pass.anchor,
                    pass.visual_group,
                    pass.anchor_scope,
                );
                if draw_end > scene_cursor {
                    let active_work = scene_work_state.active_work();
                    if renderer.runtime.effect_trace.enabled() {
                        let metrics = scene_work_state.work_trace_metrics();
                        renderer.runtime.effect_trace.scene_replay_boundary(
                            "begin",
                            pass,
                            scene_advance_reason,
                            scene_cursor,
                            draw_end,
                            metrics.0,
                            metrics.1,
                            metrics.2,
                            metrics.3,
                            metrics.4,
                        );
                    }
                    let mut checkpoint_command_upper_bound = 0;
                    let checkpoint_scene_replay = if should_time_checkpoint_scene_replay(
                        Some(scene_advance_reason),
                        pass.kind,
                        pass.checkpoint_dependencies.len(),
                        graph_scope.is_some(),
                        scene_cursor,
                        draw_end,
                        !active_work.is_empty(),
                        renderer.runtime.capture_in_progress,
                    ) {
                        let work = scene_replay_work(
                            scene_cursor,
                            draw_end,
                            renderer.scene.commands.len(),
                            active_work,
                            scene_work_state.pending_checkpoint_requirements(),
                        );
                        checkpoint_command_upper_bound = work.command_count;
                        graph_scope.and_then(|scope| {
                            renderer
                                .runtime
                                .effect_gpu_profiler
                                .begin_checkpoint_scene_replay(
                                    renderer.gl,
                                    scope,
                                    u64::from(pass.id.get()),
                                    pass.instance.get(),
                                    pass.kind,
                                    pass.checkpoint_dependencies.len(),
                                    work,
                                )
                        })
                    } else {
                        None
                    };
                    let mut checkpoint_command_timing = match (graph_scope, checkpoint_scene_replay)
                    {
                        (Some(scope), Some(parent)) => renderer
                            .runtime
                            .effect_gpu_profiler
                            .reserve_checkpoint_replay_command_attribution(
                                scope,
                                parent,
                                u64::from(pass.id.get()),
                                pass.instance.get(),
                                pass.kind,
                                pass.checkpoint_dependencies.len(),
                                checkpoint_command_upper_bound,
                            ),
                        _ => None,
                    };
                    let replay_host_start =
                        checkpoint_scene_replay.as_ref().map(|_| Instant::now());
                    let replay_stats_before = checkpoint_scene_replay
                        .as_ref()
                        .map(|_| renderer.scene.frame_stats);
                    let draw_result =
                        if let Some(command_timing) = checkpoint_command_timing.as_mut() {
                            renderer.draw_effect_scene_range_with_command_attribution(
                                active_work,
                                scene_cursor,
                                draw_end,
                                framebuffer_origin,
                                targets.composition_draw,
                                command_timing,
                            )
                        } else {
                            renderer.draw_effect_scene_range(
                                active_work,
                                scene_cursor,
                                draw_end,
                                framebuffer_origin,
                                targets.composition_draw,
                            )
                        };
                    if let Some(replay_span) = checkpoint_scene_replay {
                        let host_cpu_ns = monotonic_elapsed_ns(replay_host_start);
                        let detail = finalize_scene_replay_timing(
                            true,
                            || {
                                renderer
                                    .runtime
                                    .effect_gpu_profiler
                                    .end_checkpoint_scene_replay(renderer.gl, replay_span)
                            },
                            || {
                                scene_replay_execution_detail(
                                    replay_stats_before
                                        .expect("Checkpoint replay timing captured before draw"),
                                    renderer.scene.frame_stats,
                                    host_cpu_ns,
                                )
                            },
                        );
                        if let Some(detail) = detail {
                            renderer
                                .runtime
                                .effect_gpu_profiler
                                .attach_checkpoint_scene_replay_execution_detail(
                                    replay_span,
                                    detail,
                                );
                        }
                    }
                    draw_result?;
                    scene_valid_region = scene_valid_region_after_scene_advance(active_work);
                    if renderer.runtime.effect_trace.enabled() {
                        let metrics = scene_work_state.work_trace_metrics();
                        renderer.runtime.effect_trace.scene_replay_boundary(
                            "end",
                            pass,
                            scene_advance_reason,
                            scene_cursor,
                            draw_end,
                            metrics.0,
                            metrics.1,
                            metrics.2,
                            metrics.3,
                            metrics.4,
                        );
                    }
                    scene_cursor = draw_end;
                }
            }
            if matches!(
                pass.kind,
                RenderPassKind::Composite | RenderPassKind::OutputPostProcess
            ) {
                let (draw_end, next_cursor) = composition_range_with_metadata(
                    &renderer.scene.commands,
                    &renderer.scene.capture_layers,
                    &renderer.scene.capture_visual_groups,
                    pass.anchor,
                    pass.visual_group,
                    pass.anchor_scope,
                );
                if renderer.runtime.effect_trace.enabled() {
                    let metrics = scene_work_state.work_trace_metrics();
                    renderer.runtime.effect_trace.scene_replay_boundary(
                        "begin",
                        pass,
                        "composite_advance",
                        scene_cursor,
                        draw_end,
                        metrics.0,
                        metrics.1,
                        metrics.2,
                        metrics.3,
                        metrics.4,
                    );
                }
                let active_work = scene_work_state.active_work();
                let composite_scene_replay = if should_time_composite_scene_replay(
                    pass.kind,
                    graph_scope.is_some(),
                    scene_cursor,
                    draw_end,
                    !active_work.is_empty(),
                    renderer.runtime.capture_in_progress,
                ) {
                    let work = composite_scene_replay_work(
                        scene_cursor,
                        draw_end,
                        renderer.scene.commands.len(),
                        active_work,
                        scene_work_state.pending_checkpoint_requirements(),
                    );
                    graph_scope.and_then(|scope| {
                        renderer
                            .runtime
                            .effect_gpu_profiler
                            .begin_composite_scene_replay(
                                renderer.gl,
                                scope,
                                u64::from(pass.id.get()),
                                pass.instance.get(),
                                work,
                            )
                    })
                } else {
                    None
                };
                let replay_host_start = composite_scene_replay.as_ref().map(|_| Instant::now());
                let replay_stats_before = composite_scene_replay
                    .as_ref()
                    .map(|_| renderer.scene.frame_stats);
                let draw_result = renderer.draw_effect_scene_range(
                    active_work,
                    scene_cursor,
                    draw_end,
                    framebuffer_origin,
                    targets.composition_draw,
                );
                if let Some(replay_span) = composite_scene_replay {
                    let host_cpu_ns = monotonic_elapsed_ns(replay_host_start);
                    let detail = finalize_composite_scene_replay_timing(
                        true,
                        || {
                            renderer
                                .runtime
                                .effect_gpu_profiler
                                .end_composite_scene_replay(renderer.gl, replay_span)
                        },
                        || {
                            composite_scene_replay_execution_detail(
                                replay_stats_before
                                    .expect("Composite replay timing captured before draw"),
                                renderer.scene.frame_stats,
                                host_cpu_ns,
                            )
                        },
                    );
                    if let Some(detail) = detail {
                        renderer
                            .runtime
                            .effect_gpu_profiler
                            .attach_composite_scene_replay_execution_detail(replay_span, detail);
                    }
                }
                draw_result?;
                if draw_end > scene_cursor {
                    scene_valid_region = scene_valid_region_after_scene_advance(active_work);
                }
                if renderer.runtime.effect_trace.enabled() {
                    let metrics = scene_work_state.work_trace_metrics();
                    renderer.runtime.effect_trace.scene_replay_boundary(
                        "end",
                        pass,
                        "composite_advance",
                        scene_cursor,
                        draw_end,
                        metrics.0,
                        metrics.1,
                        metrics.2,
                        metrics.3,
                        metrics.4,
                    );
                }
                scene_cursor = next_cursor.max(scene_cursor);
            }
            // The checkpoint source validity proof only feeds the effect trace
            // and the debug invariant check. Release frames skip it: with
            // regional demand its region algebra is quadratic in the demanded
            // rect count and dominated render-thread CPU for stacked blurs.
            if (cfg!(any(debug_assertions, test)) || renderer.runtime.effect_trace.enabled())
                && is_direct_framebuffer_capture(pass, scene_baseline_authority, debug_config)
            {
                let regional_pass_demand = demand.has_pass_plan()
                    && demand.plan_stats().planner_policy
                        == oblivion_one::effects::EffectDemandPlannerPolicy::Regional
                    && !demand.plan_stats().regional_fallback;
                // The regional solver validates only the capture pixels this
                // frame requested. Legacy and fallback plans keep their
                // existing full-texture validity check.
                let required = if regional_pass_demand {
                    demand
                        .pass_output_region(pass.id)
                        .cloned()
                        .unwrap_or_else(|| capture_required_domain(graph, pass))
                } else {
                    capture_required_domain(graph, pass)
                };
                let required_effect_region =
                    checkpoint_dependency_influence_region(graph, pass, &required);
                let mut dependency_validity = Vec::new();
                for dependency in &pass.checkpoint_dependencies {
                    let Some(dependency_pass) = graph
                        .passes
                        .iter()
                        .find(|candidate| candidate.id == *dependency)
                    else {
                        continue;
                    };
                    let dependency_influence = graph
                        .instances
                        .iter()
                        .find(|instance| instance.id == dependency_pass.instance)
                        .map(|instance| instance.output_influence_region.intersect(&required))
                        .unwrap_or_else(EffectRegion::empty);
                    let dependency_valid = effect_valid_regions
                        .get(&dependency_pass.instance)
                        .cloned()
                        .unwrap_or_else(EffectRegion::empty);
                    dependency_validity.push((dependency_influence, dependency_valid));
                }
                let validity = checkpoint_source_semantic_validity(
                    &required,
                    &scene_valid_region,
                    &required_effect_region,
                    &dependency_validity,
                );
                if renderer.runtime.effect_trace.enabled() {
                    renderer.runtime.effect_trace.checkpoint_source_validity(
                        pass,
                        validity.required_rect_count,
                        validity.required_bounding_box,
                        validity.valid_rect_count,
                        validity.valid_bounding_box,
                        validity.missing.rects().len(),
                        validity
                            .missing
                            .bounding_rect()
                            .map(|rect| (rect.x, rect.y, rect.width, rect.height)),
                        effect_region_pixels(&validity.missing),
                    );
                }
                #[cfg(any(debug_assertions, test))]
                if !validity.missing.is_empty() {
                    let error = EffectExecutionInvariantError::InvalidCheckpointSource {
                        pass: pass.id,
                        missing: validity.missing,
                    };
                    renderer.runtime.effect_trace.invariant_failure(&error);
                    return Err(Box::new(error));
                }
            }
            if renderer.runtime.effect_trace.enabled() {
                renderer.runtime.effect_trace.pass_boundary(
                    "validate_begin",
                    pass,
                    graph,
                    textures,
                    pass_trace_summary(
                        renderer,
                        graph,
                        pass,
                        demand,
                        &execution_damage.region,
                        scene_work_rects,
                        framebuffer_origin,
                        scene_baseline_authority,
                        debug_config,
                        capture_plan,
                    ),
                );
            }
            let validation_result = validate_effect_pass_resources(
                renderer,
                graph,
                physical_pass,
                textures,
                &execution_damage.region,
                framebuffer_origin,
            );
            if renderer.runtime.effect_trace.enabled() {
                renderer.runtime.effect_trace.pass_boundary(
                    "validate_end",
                    pass,
                    graph,
                    textures,
                    pass_trace_summary(
                        renderer,
                        graph,
                        pass,
                        demand,
                        &execution_damage.region,
                        scene_work_rects,
                        framebuffer_origin,
                        scene_baseline_authority,
                        debug_config,
                        capture_plan,
                    ),
                );
            }
            if let Err(error) = validation_result {
                renderer.runtime.effect_trace.invariant_failure(&error);
                return Err(Box::new(error));
            }
            #[cfg(any(debug_assertions, test))]
            if let Err(error) = validate_current_frame_input_regions(
                graph,
                physical_pass,
                &execution_damage.region,
                &valid_regions,
            ) {
                renderer.runtime.effect_trace.invariant_failure(&error);
                return Err(Box::new(error));
            }
            if renderer.runtime.effect_trace.enabled() {
                renderer.runtime.effect_trace.pass_boundary(
                    "execute_begin",
                    pass,
                    graph,
                    textures,
                    pass_trace_summary(
                        renderer,
                        graph,
                        pass,
                        demand,
                        &execution_damage.region,
                        scene_work_rects,
                        framebuffer_origin,
                        scene_baseline_authority,
                        debug_config,
                        capture_plan,
                    ),
                );
            }
            let pass_timing = graph_scope.and_then(|scope| {
                if renderer.runtime.capture_in_progress {
                    return None;
                }
                let output_target = pass.output.and_then(|output_id| {
                    graph
                        .textures
                        .iter()
                        .find(|texture| texture.id == output_id)
                });
                let damage_bbox_pixels =
                    execution_damage.region.bounding_rect().map_or(0, |rect| {
                        u64::from(rect.width).saturating_mul(u64::from(rect.height))
                    });
                let cost = if renderer.runtime.effect_gpu_profiler.cost_model_enabled()
                    && !fusion_plan.by_consumer.contains_key(&pass.id)
                    && !fusion_plan.by_capture.contains_key(&pass.id)
                {
                    #[cfg(test)]
                    let diagnostic = terminal_replay.is_some();
                    #[cfg(not(test))]
                    let diagnostic = false;
                    if diagnostic {
                        None
                    } else if renderer
                        .runtime
                        .effect_gpu_profiler
                        .physical_cost_formats_enabled()
                    {
                        super::super::gpu_timing::CostWork::from_pass_with_storage(
                            graph,
                            physical_pass,
                            &execution_damage.region,
                            renderer.runtime.canonical_blur_semantics_policy
                                == super::super::CanonicalBlurSemanticsPolicy::Canonical,
                            // External output storage is not a pool binding;
                            // exclude unknown storage from physical training.
                            |t| textures.get(&t.id).map(|b| b.storage_bytes_per_pixel()),
                        )
                    } else {
                        super::super::gpu_timing::CostWork::from_pass(
                            graph,
                            physical_pass,
                            &execution_damage.region,
                            renderer.runtime.canonical_blur_semantics_policy
                                == super::super::CanonicalBlurSemanticsPolicy::Canonical,
                        )
                    }
                } else {
                    None
                };
                if cost.is_some() {
                    stats.cost_eligible_passes = stats.cost_eligible_passes.saturating_add(1);
                }
                let work = PassTimingWork {
                    cost,
                    cost_prediction_ns: None,
                    effect_pixels: effect_region_pixels(&execution_damage.region),
                    damage_rect_count: execution_damage.region.rects().len(),
                    damage_bbox_pixels,
                    target_width: output_target.map_or(0, |texture| texture.width),
                    target_height: output_target.map_or(0, |texture| texture.height),
                };
                let capture_metadata = capture_timing_metadata(pass, capture_plan);
                renderer.runtime.effect_gpu_profiler.begin_pass(
                    renderer.gl,
                    scope,
                    u64::from(pass.id.get()),
                    pass.instance.get(),
                    pass.kind,
                    work,
                    capture_metadata,
                )
            });
            if let Some(predicted_ns) = pass_timing.and_then(|span| span.cost_prediction_ns) {
                stats.cost_predicted_passes = stats.cost_predicted_passes.saturating_add(1);
                stats.cost_predicted_ns = stats.cost_predicted_ns.saturating_add(predicted_ns);
            }
            super::pass_counters::record_pass(
                pass.kind,
                pass.instance,
                shared_backdrop_instances.contains(&pass.instance),
            );
            let execute_host_start = pass_timing
                .filter(|span| span.host_timing_enabled())
                .map(|_| Instant::now());
            #[cfg(test)]
            let execute_result = match (
                terminal_replay.as_ref().map(|replay| replay.mode),
                diagnostic_tail,
            ) {
                (Some(TerminalBoundaryReplay::CanonicalLegacyUp2), Some(tail))
                    if tail.upsample.id == pass.id =>
                {
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::LegacyCanonicalUp2,
                        None,
                        None,
                        framebuffer_origin,
                        true,
                        &execution_damage.region,
                    )
                    .map(|()| None)
                }
                (Some(TerminalBoundaryReplay::CanonicalStaged), Some(tail))
                    if tail.upsample.id == pass.id =>
                {
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::LegacyCanonicalUp2,
                        None,
                        None,
                        framebuffer_origin,
                        true,
                        &execution_damage.region,
                    )
                    .map(|()| None)
                }
                (Some(TerminalBoundaryReplay::CanonicalStaged), Some(tail))
                    if tail.fragment.id == pass.id =>
                {
                    let stage = physical_pass
                        .stage
                        .as_ref()
                        .expect("canonical Fragment retains its material stage");
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::CanonicalMaterial,
                        Some((stage, &physical_pass.fused_stages)),
                        None,
                        framebuffer_origin,
                        false,
                        &execution_damage.region,
                    )
                    .map(|()| None)
                }
                (Some(TerminalBoundaryReplay::FuseUp2AndFragment), Some(tail))
                    if tail.fragment.id == pass.id =>
                {
                    let stage = physical_pass
                        .stage
                        .as_ref()
                        .expect("diagnostic fused Fragment retains its stage");
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::LegacyUp2AndFragment,
                        Some((stage, &physical_pass.fused_stages)),
                        None,
                        framebuffer_origin,
                        true,
                        &execution_damage.region,
                    )
                    .map(|()| None)
                }
                (Some(TerminalBoundaryReplay::TerminalQ1Only), _)
                    if pass.terminal_kawase.is_some() =>
                {
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::TerminalQ1Only,
                        None,
                        None,
                        framebuffer_origin,
                        true,
                        &execution_damage.region,
                    )
                    .map(|()| {
                        stats.composites = stats.composites.saturating_add(1);
                        None
                    })
                }
                (Some(TerminalBoundaryReplay::TerminalQ2Only), _)
                    if pass.terminal_kawase.is_some() =>
                {
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::TerminalQ2Only,
                        None,
                        None,
                        framebuffer_origin,
                        true,
                        &execution_damage.region,
                    )
                    .map(|()| {
                        stats.composites = stats.composites.saturating_add(1);
                        None
                    })
                }
                (Some(TerminalBoundaryReplay::TerminalQ1Q2), _)
                    if pass.terminal_kawase.is_some() =>
                {
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::TerminalQ1Q2,
                        None,
                        None,
                        framebuffer_origin,
                        true,
                        &execution_damage.region,
                    )
                    .map(|()| {
                        stats.composites = stats.composites.saturating_add(1);
                        None
                    })
                }
                (Some(TerminalBoundaryReplay::CanonicalTerminalQ1Q2), _)
                    if pass.terminal_kawase.is_some() =>
                {
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::CanonicalTerminalQ1Q2,
                        None,
                        None,
                        framebuffer_origin,
                        true,
                        &execution_damage.region,
                    )
                    .map(|()| {
                        stats.composites = stats.composites.saturating_add(1);
                        None
                    })
                }
                (Some(TerminalBoundaryReplay::FuseFragmentAndComposite), Some(tail))
                    if tail.composite.id == pass.id =>
                {
                    let stage = tail
                        .fragment
                        .stage
                        .as_ref()
                        .expect("diagnostic composite retains its local Fragment stage");
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::MaterialAndComposite,
                        Some((stage, &tail.fragment.fused_stages)),
                        None,
                        framebuffer_origin,
                        false,
                        &execution_damage.region,
                    )
                    .map(|()| {
                        stats.composites = stats.composites.saturating_add(1);
                        None
                    })
                }
                (Some(TerminalBoundaryReplay::MaterialOnlyProbe), Some(tail))
                    if tail.fragment.id == pass.id =>
                {
                    let stage = physical_pass
                        .stage
                        .as_ref()
                        .expect("material-only probe retains its local stage");
                    super::pass_exec::execute_fullscreen_pass_diagnostic(
                        renderer,
                        graph,
                        textures,
                        physical_pass,
                        targets,
                        super::pass_exec::DiagnosticFullscreenShader::MaterialOnlyQ2,
                        Some((stage, &physical_pass.fused_stages)),
                        None,
                        framebuffer_origin,
                        false,
                        &execution_damage.region,
                    )
                    .map(|()| None)
                }
                _ => execute_pass(
                    renderer,
                    graph,
                    textures,
                    physical_pass,
                    targets,
                    framebuffer_origin,
                    &execution_damage.region,
                    scene_baseline_authority,
                    debug_config,
                    capture_plan,
                    &checkpoint_causal_stability,
                    graph_scope.is_some(),
                    fusion_plan
                        .by_capture
                        .get(&pass.id)
                        .or_else(|| fusion_plan.by_consumer.get(&pass.id))
                        .copied(),
                    &mut stats,
                ),
            };
            #[cfg(not(test))]
            let execute_result = execute_pass(
                renderer,
                graph,
                textures,
                physical_pass,
                targets,
                framebuffer_origin,
                &execution_damage.region,
                scene_baseline_authority,
                debug_config,
                capture_plan,
                &checkpoint_causal_stability,
                graph_scope.is_some(),
                fusion_plan
                    .by_capture
                    .get(&pass.id)
                    .or_else(|| fusion_plan.by_consumer.get(&pass.id))
                    .copied(),
                &mut stats,
            );
            let execute_host_ns = monotonic_elapsed_ns(execute_host_start);
            let mut replay_execution = execute_result.as_ref().ok().copied().flatten();
            if format_diagnostic
                && let Some(detail) = replay_execution.as_mut()
                && detail.capture_cost_key.is_some_and(|k| k.transient_target)
            {
                detail.capture_cost_key = None;
            }

            finalize_pass_timing_and_replay_detail(
                || {
                    renderer.runtime.effect_gpu_profiler.end_pass(
                        renderer.gl,
                        pass_timing,
                        replay_execution,
                        execute_host_ns,
                    );
                },
                replay_execution,
                |detail| stats.record_replay_capture_detail(detail),
            );
            if renderer.runtime.effect_trace.enabled() {
                renderer.runtime.effect_trace.pass_boundary(
                    "execute_end",
                    pass,
                    graph,
                    textures,
                    pass_trace_summary(
                        renderer,
                        graph,
                        pass,
                        demand,
                        &execution_damage.region,
                        scene_work_rects,
                        framebuffer_origin,
                        scene_baseline_authority,
                        debug_config,
                        capture_plan,
                    ),
                );
            }
            if let Err(error) = execute_result {
                if let Some(invariant) = error.downcast_ref::<EffectExecutionInvariantError>() {
                    renderer.runtime.effect_trace.invariant_failure(invariant);
                }
                return Err(error);
            }
            if shared_captures.is_active()
                && !diagnostic
                && !fusion_plan.by_consumer.contains_key(&pass.id)
            {
                shared_captures.mark_ready(
                    renderer,
                    graph,
                    pass,
                    textures,
                    replay_execution,
                    &execution_damage.region,
                );
            }
            #[cfg(test)]
            if let Some(replay) = terminal_replay.as_deref_mut() {
                match replay.mode {
                    TerminalBoundaryReplay::KawaseOnlyProbe
                        if replay.probe_passes.contains(&pass.id)
                            && pass.kind == RenderPassKind::DualKawaseUpsample =>
                    {
                        let capture = capture_terminal_stage_probe(
                            renderer,
                            graph,
                            textures,
                            pass,
                            targets,
                            framebuffer_origin,
                            super::pass_exec::DiagnosticFullscreenShader::TerminalKawaseOnly,
                            None,
                        )?;
                        replay
                            .stage_probes
                            .insert((pass.id, TerminalDiagnosticStage::Up2), capture);
                        for (stage, shader) in [
                            (
                                TerminalDiagnosticStage::Up2Q1,
                                super::pass_exec::DiagnosticFullscreenShader::TerminalKawaseQ1Only,
                            ),
                            (
                                TerminalDiagnosticStage::Up2RawBlueBits,
                                super::pass_exec::DiagnosticFullscreenShader::TerminalKawaseRawBlueBits,
                            ),
                            (
                                TerminalDiagnosticStage::Up2Q1BlueBits,
                                super::pass_exec::DiagnosticFullscreenShader::TerminalKawaseQ1BlueBits,
                            ),
                            (
                                TerminalDiagnosticStage::Up2RawRedBits,
                                super::pass_exec::DiagnosticFullscreenShader::TerminalKawaseRawRedBits,
                            ),
                            (
                                TerminalDiagnosticStage::Up2RawGreenBits,
                                super::pass_exec::DiagnosticFullscreenShader::TerminalKawaseRawGreenBits,
                            ),
                            (
                                TerminalDiagnosticStage::Up2Q1RedBits,
                                super::pass_exec::DiagnosticFullscreenShader::TerminalKawaseQ1RedBits,
                            ),
                            (
                                TerminalDiagnosticStage::Up2Q1GreenBits,
                                super::pass_exec::DiagnosticFullscreenShader::TerminalKawaseQ1GreenBits,
                            ),
                        ] {
                            let capture = capture_terminal_stage_probe(
                                renderer,
                                graph,
                                textures,
                                pass,
                                targets,
                                framebuffer_origin,
                                shader,
                                None,
                            )?;
                            replay.stage_probes.insert((pass.id, stage), capture);
                        }
                    }
                    TerminalBoundaryReplay::FragmentBoundaryProbe
                    | TerminalBoundaryReplay::CanonicalLegacyUp2
                        if replay.probe_passes.contains(&pass.id)
                            && pass.kind == RenderPassKind::Fragment =>
                    {
                        let local_stage = pass.stage.as_ref().ok_or_else(|| {
                            io::Error::other("Fragment boundary probe has no stage")
                        })?;
                        for (probe_stage, shader) in [
                            (
                                TerminalDiagnosticStage::FragmentRawBlueBits,
                                super::pass_exec::DiagnosticFullscreenShader::MaterialRawBlueBits,
                            ),
                            (
                                TerminalDiagnosticStage::FragmentQ2BlueBits,
                                super::pass_exec::DiagnosticFullscreenShader::MaterialQ2BlueBits,
                            ),
                            (
                                TerminalDiagnosticStage::FragmentRawRedBits,
                                super::pass_exec::DiagnosticFullscreenShader::MaterialRawRedBits,
                            ),
                            (
                                TerminalDiagnosticStage::FragmentRawGreenBits,
                                super::pass_exec::DiagnosticFullscreenShader::MaterialRawGreenBits,
                            ),
                            (
                                TerminalDiagnosticStage::FragmentQ2RedBits,
                                super::pass_exec::DiagnosticFullscreenShader::MaterialQ2RedBits,
                            ),
                            (
                                TerminalDiagnosticStage::FragmentQ2GreenBits,
                                super::pass_exec::DiagnosticFullscreenShader::MaterialQ2GreenBits,
                            ),
                        ] {
                            let capture = capture_terminal_stage_probe(
                                renderer,
                                graph,
                                textures,
                                pass,
                                targets,
                                framebuffer_origin,
                                shader,
                                Some((local_stage, &pass.fused_stages)),
                            )?;
                            replay.stage_probes.insert((pass.id, probe_stage), capture);
                        }
                    }
                    TerminalBoundaryReplay::CaptureTerminalStages
                        if replay.probe_passes.contains(&pass.id)
                            && pass.terminal_kawase.is_some() =>
                    {
                        let upsample_capture = capture_terminal_stage_probe(
                            renderer,
                            graph,
                            textures,
                            pass,
                            targets,
                            framebuffer_origin,
                            super::pass_exec::DiagnosticFullscreenShader::TerminalKawaseOnly,
                            None,
                        )?;
                        let fragment_capture = capture_terminal_stage_probe(
                            renderer,
                            graph,
                            textures,
                            pass,
                            targets,
                            framebuffer_origin,
                            super::pass_exec::DiagnosticFullscreenShader::TerminalUp2AndFragment,
                            None,
                        )?;
                        replay
                            .stage_probes
                            .insert((pass.id, TerminalDiagnosticStage::Up2), upsample_capture);
                        replay.stage_probes.insert(
                            (pass.id, TerminalDiagnosticStage::Fragment),
                            fragment_capture,
                        );
                    }
                    TerminalBoundaryReplay::CanonicalTerminalQ1Q2
                        if replay.probe_passes.contains(&pass.id)
                            && pass.terminal_kawase.is_some() =>
                    {
                        let q1_capture = capture_terminal_stage_probe(
                            renderer,
                            graph,
                            textures,
                            pass,
                            targets,
                            framebuffer_origin,
                            super::pass_exec::DiagnosticFullscreenShader::CanonicalTerminalQ1Capture,
                            None,
                        )?;
                        let q2_capture = capture_terminal_stage_probe(
                            renderer,
                            graph,
                            textures,
                            pass,
                            targets,
                            framebuffer_origin,
                            super::pass_exec::DiagnosticFullscreenShader::CanonicalTerminalQ2Capture,
                            None,
                        )?;
                        let noise_capture = capture_terminal_stage_probe(
                            renderer,
                            graph,
                            textures,
                            pass,
                            targets,
                            framebuffer_origin,
                            super::pass_exec::DiagnosticFullscreenShader::CanonicalNoiseField,
                            None,
                        )?;
                        replay
                            .stage_probes
                            .insert((pass.id, TerminalDiagnosticStage::Up2), q1_capture);
                        replay
                            .stage_probes
                            .insert((pass.id, TerminalDiagnosticStage::Fragment), q2_capture);
                        replay.stage_probes.insert(
                            (pass.id, TerminalDiagnosticStage::CanonicalNoiseBits),
                            noise_capture,
                        );
                    }
                    TerminalBoundaryReplay::CanonicalStaged
                        if replay.probe_passes.contains(&pass.id)
                            && pass.kind == RenderPassKind::Fragment =>
                    {
                        let noise_capture = capture_terminal_stage_probe(
                            renderer,
                            graph,
                            textures,
                            pass,
                            targets,
                            framebuffer_origin,
                            super::pass_exec::DiagnosticFullscreenShader::CanonicalNoiseField,
                            None,
                        )?;
                        replay.stage_probes.insert(
                            (pass.id, TerminalDiagnosticStage::CanonicalNoiseBits),
                            noise_capture,
                        );
                    }
                    _ => {}
                }
            }
            #[cfg(test)]
            if terminal_replay.as_ref().is_some_and(|replay| {
                replay.capture_passes.contains(&pass.id)
                    && graph
                        .textures
                        .iter()
                        .find(|texture| Some(texture.id) == physical_pass.output)
                        .is_some_and(|plan| plan.source == GraphTextureSource::Intermediate)
            }) {
                let output_id = physical_pass
                    .output
                    .expect("captured pass output was validated");
                let output_plan = graph_texture(graph, output_id)?;
                let target = textures
                    .get(&output_id)
                    .ok_or_else(|| io::Error::other("captured pass output is not realized"))?;
                let capture =
                    capture_graph_texture(renderer, target, output_plan, targets.composition_draw)?;
                terminal_replay
                    .as_deref_mut()
                    .expect("capture request retains its observer")
                    .captures
                    .insert(pass.id, capture);
            }
            if let Some(fusion) = fusion_plan.by_consumer.get(&pass.id) {
                debug_assert_eq!(fusion.consumer_pass, pass.id);
                stats.capture_downsample_fusion_executed =
                    stats.capture_downsample_fusion_executed.saturating_add(1);
                stats.capture_downsample_fusion_output_pixels = stats
                    .capture_downsample_fusion_output_pixels
                    .saturating_add(effect_region_pixels(&execution_damage.region));
            }
            if is_direct_framebuffer_capture(pass, scene_baseline_authority, debug_config) {
                let capture_satisfied = scene_work_state.mark_capture_satisfied(pass.id);
                if capture_satisfied && renderer.runtime.effect_trace.enabled() {
                    let metrics = scene_work_state.work_trace_metrics();
                    renderer.runtime.effect_trace.scene_replay_boundary(
                        "capture_satisfied",
                        pass,
                        "capture_satisfied",
                        scene_cursor,
                        scene_cursor,
                        metrics.0,
                        metrics.1,
                        metrics.2,
                        metrics.3,
                        metrics.4,
                    );
                }
            }
            if matches!(
                pass.kind,
                RenderPassKind::Composite | RenderPassKind::OutputPostProcess
            ) {
                effect_valid_regions
                    .entry(pass.instance)
                    .and_modify(|valid| *valid = valid.union(&execution_damage.region))
                    .or_insert_with(|| execution_damage.region.clone());
            }
            #[cfg(any(debug_assertions, test))]
            {
                let output_region = record_current_frame_output_region(
                    renderer,
                    graph,
                    pass,
                    &execution_damage.region,
                    scene_baseline_authority,
                    debug_config,
                )
                .map_err(|error| {
                    renderer.runtime.effect_trace.invariant_failure(&error);
                    Box::new(error) as Box<dyn std::error::Error>
                })?;
                valid_regions.insert(pass.output.expect("validated pass output"), output_region);
            }
            stage_probe(
                renderer,
                targets.composition_draw.framebuffer,
                framebuffer_origin,
                || format!("p{}-{:?}", pass.id.get(), pass.kind),
            );
            if renderer.runtime.effect_trace.enabled() {
                renderer.runtime.effect_trace.pass_boundary(
                    "end",
                    pass,
                    graph,
                    textures,
                    pass_trace_summary(
                        renderer,
                        graph,
                        pass,
                        demand,
                        &execution_damage.region,
                        scene_work_rects,
                        framebuffer_origin,
                        scene_baseline_authority,
                        debug_config,
                        capture_plan,
                    ),
                );
            }
            // Renew only leases actually referenced by an executed pass.
            // In particular, planning a skipped blur never refreshes its cache.
            let mut cache_use_time = None;
            for id in physical_pass
                .inputs
                .iter()
                .copied()
                .chain(physical_pass.output)
            {
                if let Some(binding) = textures.get(&id)
                    && binding.ownership() != crate::egl_renderer::effects::resources::GraphTextureBindingOwnership::FrameTransient
                {
                    renderer.runtime.effect_resources.note_cache_binding_use(
                        binding, *cache_use_time.get_or_insert_with(Instant::now),
                    );
                }
            }
            if let Some(plan) = retained_plan.as_ref() {
                if let Some(output) = pass.output
                    && plan.is_candidate_texture(output)
                {
                    retained_produced.insert(output, execution_damage.region.clone());
                }
                if let Some(candidate) = plan.candidate_for_composite(pass.id)
                    && !candidate.hit
                {
                    retain_composite_input(renderer, candidate, textures, &mut retained_produced)?;
                }
            }
            if shared_captures.is_active() {
                releases.release_unheld(
                    &mut renderer.runtime.effect_resources,
                    pass.id,
                    textures,
                    |id| shared_captures.holds(id),
                )?;
                shared_captures.release_ended(
                    pass.id,
                    &mut renderer.runtime.effect_resources,
                    textures,
                )?;
            } else {
                releases.release(&mut renderer.runtime.effect_resources, pass.id, textures)?;
            }
            stats.passes = stats.passes.saturating_add(1);
        }
        if scene_work_state.pending_checkpoint_requirements() != 0 {
            let error = EffectExecutionInvariantError::PendingSceneCheckpointRequirements(
                scene_work_state.pending_capture_passes.to_vec(),
            );
            renderer.runtime.effect_trace.invariant_failure(&error);
            #[cfg(any(debug_assertions, test))]
            return Err(Box::new(error));
            #[cfg(not(any(debug_assertions, test)))]
            scene_work_state.force_baseline();
        }
        let final_scene_cursor_end = renderer.scene.commands.len();
        if !skip_final_scene_replay && renderer.runtime.effect_trace.enabled() {
            let metrics = scene_work_state.work_trace_metrics();
            renderer.runtime.effect_trace.final_scene_replay_boundary(
                "begin",
                scene_cursor,
                final_scene_cursor_end,
                metrics.0,
                metrics.1,
                metrics.2,
                metrics.3,
                metrics.4,
            );
        }
        if !skip_final_scene_replay {
            renderer.draw_effect_scene_range(
                scene_work_state.active_work(),
                scene_cursor,
                final_scene_cursor_end,
                framebuffer_origin,
                targets.composition_draw,
            )?;
        }
        stage_probe(
            renderer,
            targets.composition_draw.framebuffer,
            framebuffer_origin,
            || "final".into(),
        );
        if !skip_final_scene_replay && renderer.runtime.effect_trace.enabled() {
            let metrics = scene_work_state.work_trace_metrics();
            renderer.runtime.effect_trace.final_scene_replay_boundary(
                "end",
                scene_cursor,
                final_scene_cursor_end,
                metrics.0,
                metrics.1,
                metrics.2,
                metrics.3,
                metrics.4,
            );
        }
        if let Some(preservation) = scene_work_preservation.take() {
            let restore_result = restore_scene_work_preservation_context(renderer, &preservation);
            let release_result = renderer
                .runtime
                .effect_resources
                .release(preservation.texture);
            restore_result?;
            release_result?;
            stage_probe(
                renderer,
                targets.composition_draw.framebuffer,
                framebuffer_origin,
                || "restored".into(),
            );
        }
        stats.instances = selection.executed_instances.len();
        stats.scene_replay_work_overflow_fallbacks =
            scene_work_state.normalization_overflow_fallbacks;
        Ok(stats)
    })();
    if eviction_forecast {
        renderer
            .runtime
            .effect_resources
            .end_graph_eviction_forecast();
    }
    let cleanup_result = if let Some(preservation) = scene_work_preservation.take() {
        let restore_result = restore_scene_work_preservation_context(renderer, &preservation);
        let release_result = renderer
            .runtime
            .effect_resources
            .release(preservation.texture);
        restore_result.and(release_result.map_err(Into::into))
    } else {
        Ok(())
    };
    match (execution_result, cleanup_result) {
        (Ok(stats), Ok(())) => Ok(stats),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
    }
}
