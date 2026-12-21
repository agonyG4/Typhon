use super::*;

/// `TYPHON_EFFECT_CAUSAL_TRACE=1` logs, every 30th frame, which scene command
/// ends the unchanged prefix that proves capture sources unchanged.
fn causal_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_EFFECT_CAUSAL_TRACE").as_deref() == Some(std::ffi::OsStr::new("1"))
    })
}

pub(super) fn checkpoint_causal_stability_plan_for_owners(
    scene: &SceneRenderState,
    runtime: &EffectRuntime,
    graph: &CompiledFrameGraph,
    shared_backdrop_unchanged: bool,
) -> CheckpointCausalStabilityPlan {
    let mut plan = CheckpointCausalStabilityPlan::default();
    let frame_serial = runtime.effect_resources.checkpoint_frame_serial();
    let cache_baseline = runtime
        .effect_resources
        .checkpoint_causal_state_for_frame(frame_serial);
    let current_scene = scene.current_checkpoint_scene_causal_snapshot.as_ref();
    let allow_opaque_overwrite = cache_baseline
        .is_some_and(|baseline| baseline.ordinary_prefix_occlusion_allowed)
        && crate::egl_renderer::checkpoint::graph_preserves_ordinary_prefix(graph);
    let scene_damage = scene.current_scene_damage.as_ref();
    let common_prefix_end = cache_baseline
        .zip(current_scene)
        .map(|(baseline, current)| baseline.scene.unchanged_command_prefix_len(current));
    if causal_trace_enabled()
        && let (Some(baseline), Some(current), Some(prefix_end)) =
            (cache_baseline, current_scene, common_prefix_end)
        && prefix_end < current.commands.len()
        && frame_serial % 30 == 0
    {
        eprintln!(
            "typhon effect: event=causal_prefix_diff frame_serial={frame_serial} unchanged_prefix={prefix_end} previous_commands={} current_commands={} difference={} previous_layer={} current_layer={}",
            baseline.scene.commands.len(),
            current.commands.len(),
            baseline.scene.command_difference(current, prefix_end),
            baseline.scene.command_layer_debug(prefix_end),
            current.command_layer_debug(prefix_end),
        );
    }
    let passes_by_id = graph
        .passes
        .iter()
        .map(|pass| (pass.id, pass))
        .collect::<rustc_hash::FxHashMap<_, _>>();

    // Known changes to the final composite, not merely its retained input.
    // Missing entries are unknown and must never be treated as empty damage.
    let mut composited_damage = rustc_hash::FxHashMap::<EffectInstanceId, EffectRegion>::default();
    let mut shared_composites_unchanged = rustc_hash::FxHashSet::<EffectInstanceId>::default();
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
        let supported_topology = scene_captures.len() == 1 && !has_surface_capture;
        let previous_instance = cache_baseline.and_then(|state| state.effects.get(&instance.id));
        let primary_capture = scene_captures.first().copied();
        let dependency_ids = primary_capture.and_then(|pass| {
            pass.checkpoint_dependencies
                .iter()
                .map(|dependency| {
                    passes_by_id
                        .get(dependency)
                        .map(|dependency_pass| dependency_pass.instance)
                })
                .collect::<Option<Vec<_>>>()
        });
        let dependency_history_matches = previous_instance
            .zip(dependency_ids.as_ref())
            .is_some_and(|(previous, dependencies)| previous.dependencies == *dependencies);
        let legacy_dependencies_unchanged = !runtime.regional_retained_damage
            && dependency_history_matches
            && dependency_ids.as_ref().is_some_and(|dependencies| {
                dependencies.iter().all(|dependency| {
                    shared_composites_unchanged.contains(dependency)
                        || plan
                            .instances
                            .get(dependency)
                            .is_some_and(|stability| stability.output_unchanged)
                })
            });
        let composite_evidence = (runtime.regional_retained_damage || shared_backdrop_unchanged)
            .then(|| {
                crate::egl_renderer::checkpoint::checkpoint_composite_evidence(
                    scene, graph, instance,
                )
            })
            .flatten();
        let sampled_region = runtime
            .regional_retained_damage
            .then(|| {
                primary_capture
                    .and_then(|pass| {
                        graph
                            .textures
                            .iter()
                            .find(|texture| Some(texture.id) == pass.output)
                    })
                    .map(|texture| EffectRegion::from_rect(texture.domain))
            })
            .flatten();
        let sampled_region = sampled_region.as_ref().unwrap_or(&instance.capture_region);
        let dependency_damage = if runtime.regional_retained_damage && dependency_history_matches {
            dependency_ids.as_ref().and_then(|dependencies| {
                dependencies
                    .iter()
                    .try_fold(EffectRegion::empty(), |damage, dependency| {
                        Some(damage.union(composited_damage.get(dependency)?))
                    })
            })
        } else {
            None
        };
        let dependency_outputs_unchanged = if runtime.regional_retained_damage {
            dependency_damage
                .as_ref()
                .is_some_and(|damage| !damage.intersects(sampled_region))
        } else {
            legacy_dependencies_unchanged
        };
        let current_composition_boundary = primary_capture.map(|pass| {
            let (draw_end, _) = composition_range_with_metadata(
                &scene.commands,
                &scene.capture_layers,
                &scene.capture_visual_groups,
                pass.anchor,
                pass.visual_group,
                pass.anchor_scope,
            );
            (draw_end, pass.anchor, pass.visual_group, pass.anchor_scope)
        });
        // Below the boundary either nothing changed, or only surface pixels
        // changed and the frame's scene damage stays outside every pixel the
        // instance samples. Only the instance's output relies on the second
        // proof; cached captures below still require an unchanged prefix.
        let prefix_unchanged = current_composition_boundary
            .is_some_and(|(draw_end, ..)| common_prefix_end.is_some_and(|end| draw_end <= end));
        // Where the content below the instance changed, from the damage of
        // only the surfaces below it: damage above (the window itself, say)
        // never reaches its backdrop.
        let prefix_damage = (!prefix_unchanged)
            .then_some(())
            .and(current_composition_boundary)
            .and_then(|(draw_end, ..)| {
                prefix_surface_damage(
                    cache_baseline,
                    current_scene,
                    scene.current_surface_damage.as_ref(),
                    draw_end,
                    allow_opaque_overwrite,
                )
            });
        let ordinary_prefix_unchanged = prefix_unchanged
            || prefix_damage
                .as_ref()
                .is_some_and(|damage| !damage.intersects(sampled_region))
            || current_composition_boundary.is_some_and(|(draw_end, _, _, _)| {
                scene_damage_misses_unchanged_geometry(
                    cache_baseline,
                    current_scene,
                    scene_damage,
                    draw_end,
                    sampled_region,
                )
            });
        let composition_boundary_unchanged = previous_instance
            .zip(current_composition_boundary.as_ref())
            .is_some_and(|(previous, current)| {
                previous.composition_boundary.as_ref() == Some(current)
            });
        let capture_owner_unchanged = primary_capture
            .zip(previous_instance)
            .zip(current_scene)
            .is_some_and(|((pass, previous), current)| {
                previous.capture_owner_root
                    == current.presentation_owner_for_visual_group(pass.visual_group)
            });
        let source_unchanged = supported_topology
            && ordinary_prefix_unchanged
            && composition_boundary_unchanged
            && capture_owner_unchanged
            && dependency_outputs_unchanged;
        let semantic_state_unchanged = previous_instance.is_some_and(|previous| {
            previous.causal_backdrop_only
                && supported_topology
                && previous.semantic_signature == instance.semantic_signature
                && previous.frame_demand == instance.frame_demand
                && previous.frame_demand != EffectFrameDemand::Continuous
        });
        let output_unchanged = source_unchanged && semantic_state_unchanged;
        // A consumer of the shared backdrop has no capture to prove
        // unchanged: its pixels depend on that texture and itself.
        if shared_backdrop_unchanged
            && instance.frame_demand != EffectFrameDemand::Continuous
            && let (Some(previous), Some(current)) =
                (previous_instance, composite_evidence.as_ref())
            && current.shared_backdrop_draw_end.is_some()
            && previous.composite_evidence.as_ref() == Some(current)
            && previous.semantic_signature == instance.semantic_signature
            && previous.frame_demand == instance.frame_demand
            && cache_baseline
                .zip(current_scene)
                .is_some_and(|(old, new)| old.scene.output_size == new.output_size)
        {
            shared_composites_unchanged.insert(instance.id);
        }
        if runtime.regional_retained_damage {
            // With a proven unchanged composition boundary, union ordinary
            // source damage and changes from preceding effects. Expand once
            // by this instance's declared sampling footprint.
            if supported_topology
                && composition_boundary_unchanged
                && capture_owner_unchanged
                && semantic_state_unchanged
                && let Some(dependencies) = dependency_damage.as_ref()
                && let Some(ordinary) = if ordinary_prefix_unchanged {
                    Some(EffectRegion::empty())
                } else {
                    prefix_damage.clone()
                }
                && let Some(bounds) =
                    EffectRect::new(0, 0, scene.current_size.0, scene.current_size.1)
            {
                let damage = ordinary.union(dependencies).intersect(sampled_region);
                if !damage.is_empty() {
                    plan.backdrop_damage.insert(
                        instance.id,
                        damage.expand_clamped_xy(
                            instance.sample_radius.0,
                            instance.sample_radius.1,
                            bounds,
                        ),
                    );
                }
            }
            // A resize-stable semantic signature does not cover mask or
            // opacity changes. Compare final composite evidence separately.
            if let Some(current) = composite_evidence.as_ref()
                && previous_instance.and_then(|previous| previous.composite_evidence.as_ref())
                    == Some(current)
                && cache_baseline
                    .zip(current_scene)
                    .is_some_and(|(old, new)| old.scene.output_size == new.output_size)
            {
                if output_unchanged || shared_composites_unchanged.contains(&instance.id) {
                    composited_damage.insert(instance.id, EffectRegion::empty());
                } else if let Some(damage) = plan.backdrop_damage.get(&instance.id) {
                    composited_damage.insert(instance.id, damage.intersect(&current.region));
                }
            }
        } else if !ordinary_prefix_unchanged
            && supported_topology
            && composition_boundary_unchanged
            && capture_owner_unchanged
            && dependency_outputs_unchanged
            && semantic_state_unchanged
            && let Some(damage) = prefix_damage.as_ref()
            && let Some(bounds) = oblivion_one::effects::EffectRect::new(
                0,
                0,
                scene.current_size.0,
                scene.current_size.1,
            )
        {
            plan.backdrop_damage.insert(
                instance.id,
                damage.expand_clamped_xy(
                    instance.sample_radius.0,
                    instance.sample_radius.1,
                    bounds,
                ),
            );
        }
        let mut miss_reasons = 0;
        if !output_unchanged {
            use super::pass_counters::*;
            let prefix_unchanged = current_composition_boundary
                .is_some_and(|(draw_end, ..)| common_prefix_end.is_some_and(|end| draw_end <= end));
            if !ordinary_prefix_unchanged && !prefix_unchanged {
                let only_content = current_composition_boundary.is_some_and(|(draw_end, ..)| {
                    cache_baseline
                        .zip(current_scene)
                        .is_some_and(|(baseline, current)| {
                            baseline
                                .scene
                                .only_surface_content_changed_before(current, draw_end)
                        })
                });
                miss_reasons |= match (only_content, scene_damage) {
                    (false, _) => STABILITY_MISS_GEOMETRY,
                    (true, None) => STABILITY_MISS_NO_DAMAGE,
                    (true, Some(_)) => STABILITY_MISS_DAMAGE_IN_SAMPLED,
                };
            }
            if !supported_topology {
                miss_reasons |= STABILITY_MISS_TOPOLOGY;
            }
            if !composition_boundary_unchanged {
                miss_reasons |= STABILITY_MISS_BOUNDARY;
            }
            if !capture_owner_unchanged {
                miss_reasons |= STABILITY_MISS_OWNER;
            }
            if !dependency_outputs_unchanged {
                miss_reasons |= STABILITY_MISS_DEPENDENCY;
            }
            if !semantic_state_unchanged {
                miss_reasons |= STABILITY_MISS_SEMANTIC;
            }
        }
        let instance_stability = EffectInstanceCausalStability {
            miss_reasons,
            ordinary_prefix_unchanged,
            dependency_outputs_unchanged,
            source_unchanged,
            output_unchanged,
        };
        plan.instances.insert(instance.id, instance_stability);

        for pass in scene_captures {
            let pass_dependency_ids = pass
                .checkpoint_dependencies
                .iter()
                .map(|dependency| {
                    passes_by_id
                        .get(dependency)
                        .map(|dependency_pass| dependency_pass.instance)
                })
                .collect::<Option<Vec<_>>>();
            let pass_dependency_history_matches = previous_instance
                .zip(pass_dependency_ids.as_ref())
                .is_some_and(|(previous, dependencies)| previous.dependencies == *dependencies);
            let pass_dependencies_unchanged = pass_dependency_history_matches
                && pass_dependency_ids.as_ref().is_some_and(|dependencies| {
                    dependencies.iter().all(|dependency| {
                        plan.instances
                            .get(dependency)
                            .is_some_and(|stability| stability.output_unchanged)
                            && (!runtime.regional_retained_damage
                                || composited_damage
                                    .get(dependency)
                                    .is_some_and(EffectRegion::is_empty))
                    })
                });
            let (draw_end, _) = composition_range_with_metadata(
                &scene.commands,
                &scene.capture_layers,
                &scene.capture_visual_groups,
                pass.anchor,
                pass.visual_group,
                pass.anchor_scope,
            );
            let pass_prefix_unchanged =
                common_prefix_end.is_some_and(|common_prefix_end| draw_end <= common_prefix_end);
            let pass_composition_boundary =
                (draw_end, pass.anchor, pass.visual_group, pass.anchor_scope);
            let pass_composition_boundary_unchanged = previous_instance.is_some_and(|previous| {
                previous.composition_boundary == Some(pass_composition_boundary)
            });
            let pass_owner_unchanged =
                previous_instance
                    .zip(current_scene)
                    .is_some_and(|(previous, current)| {
                        previous.capture_owner_root
                            == current.presentation_owner_for_visual_group(pass.visual_group)
                    });
            let pass_source_unchanged = supported_topology
                && pass_prefix_unchanged
                && pass_composition_boundary_unchanged
                && pass_owner_unchanged
                && pass_dependencies_unchanged;
            // Replay bypasses some presentation attenuation/clipping. Do not
            // use ordinary opaque-overwrite proofs or geometry transitions to
            // repair its persistent texture. Require unchanged command
            // drawing and a complete per-surface damage proof.
            if runtime.regional_replay_capture
                && supported_topology
                && !pass_source_unchanged
                && pass.checkpoint_dependencies.is_empty()
                && pass_dependency_history_matches
                && pass_composition_boundary_unchanged
                && pass_owner_unchanged
                && let (Some(baseline), Some(current), Some(surface_damage)) = (
                    cache_baseline,
                    current_scene,
                    scene.current_surface_damage.as_ref(),
                )
                && baseline
                    .scene
                    .only_surface_content_changed_before(current, draw_end)
                // The projected surface damage describes ordinary visible
                // content. Restrict changed draws to exact unscaled sampling
                // and exclude presentation clipping/owner bypass.
                && baseline.scene.commands[..draw_end].iter().zip(&current.commands[..draw_end])
                    .all(|(old, new)| old.pixel_source == new.pixel_source
                        || (new.sampling == crate::egl_renderer::geometry::SurfaceSampling::ExactNearest
                            && new.presentation_clip.is_none()
                            && new.presentation_owner_root.is_none()))
                && let Some(damage) =
                    baseline
                        .scene
                        .prefix_change_damage(current, draw_end, surface_damage, false)
                && let Some(texture) = pass
                    .output
                    .and_then(|id| graph.textures.iter().find(|texture| texture.id == id))
                && texture.width == texture.domain.width
                && texture.height == texture.domain.height
            {
                // Include a conservative one-pixel rasterization halo;
                // the full snapped capture domain, not consumer demand, is
                // the validity contract of this cache.
                let damage = damage.expand_clamped_xy(1, 1, texture.domain);
                plan.replay_capture_damage.insert(pass.id, damage);
            }
            let unproven_reason = if pass_source_unchanged {
                None
            } else if cache_baseline.is_none() || current_scene.is_none() {
                Some(CheckpointCausalUnprovenReason::NoCacheBaseline)
            } else if !pass_prefix_unchanged
                || !pass_composition_boundary_unchanged
                || !pass_owner_unchanged
            {
                Some(CheckpointCausalUnprovenReason::ScenePrefixChanged)
            } else if !pass_dependencies_unchanged {
                Some(CheckpointCausalUnprovenReason::DependencyChanged)
            } else {
                Some(CheckpointCausalUnprovenReason::UnsupportedTopology)
            };
            plan.captures.insert(
                pass.id,
                CheckpointCaptureCausalStability {
                    ordinary_prefix_unchanged: pass_prefix_unchanged,
                    dependency_outputs_unchanged: pass_dependencies_unchanged,
                    source_unchanged: pass_source_unchanged,
                    unproven_reason,
                },
            );
        }
    }
    plan
}

/// Proves the scene below `draw_end` unchanged inside `capture_region` when
/// the commands differ only in surface pixels and the frame's scene damage,
/// which covers every changed surface pixel since the last presented frame
/// (and so since the baseline frame), misses the sampled region.
/// Where the scene below `draw_end` may have changed since the cache
/// baseline: surface damage for content-only changes, old and new bounds
/// for anything else.
fn prefix_surface_damage(
    baseline: Option<&crate::egl_renderer::checkpoint::CheckpointCausalState>,
    current: Option<&crate::egl_renderer::checkpoint::EglCheckpointSceneCausalSnapshot>,
    surface_damage: Option<&rustc_hash::FxHashMap<u32, EffectRegion>>,
    draw_end: usize,
    allow_opaque_overwrite: bool,
) -> Option<EffectRegion> {
    baseline?.scene.prefix_change_damage(
        current?,
        draw_end,
        surface_damage?,
        allow_opaque_overwrite,
    )
}

fn scene_damage_misses_unchanged_geometry(
    baseline: Option<&crate::egl_renderer::checkpoint::CheckpointCausalState>,
    current: Option<&crate::egl_renderer::checkpoint::EglCheckpointSceneCausalSnapshot>,
    scene_damage: Option<&EffectRegion>,
    draw_end: usize,
    capture_region: &EffectRegion,
) -> bool {
    let (Some(baseline), Some(current), Some(scene_damage)) = (baseline, current, scene_damage)
    else {
        return false;
    };
    !capture_region.is_empty()
        && !scene_damage.intersects(capture_region)
        && baseline
            .scene
            .only_surface_content_changed_before(current, draw_end)
}

#[cfg(test)]
pub(crate) fn checkpoint_causal_stability_plan(
    renderer: &super::super::super::GlesSceneRenderer,
    graph: &CompiledFrameGraph,
) -> CheckpointCausalStabilityPlan {
    checkpoint_causal_stability_plan_for_owners(
        &renderer.scene_state,
        &renderer.effect_runtime,
        graph,
        false,
    )
}

#[cfg(test)]
pub(crate) fn checkpoint_causal_stability_plan_with_shared_backdrop(
    renderer: &super::super::super::GlesSceneRenderer,
    graph: &CompiledFrameGraph,
    shared_backdrop_unchanged: bool,
) -> CheckpointCausalStabilityPlan {
    checkpoint_causal_stability_plan_for_owners(
        &renderer.scene_state,
        &renderer.effect_runtime,
        graph,
        shared_backdrop_unchanged,
    )
}

pub(super) fn checkpoint_update_materialization_plan(
    frame_damage: &EffectRegion,
    capture_domain: oblivion_one::effects::EffectRect,
    output_size: (u32, u32),
) -> CaptureMaterializationPlan {
    let clipped = frame_damage.intersect_rect(capture_domain);
    if clipped.is_empty() {
        return CaptureMaterializationPlan {
            region: EffectRegion::empty(),
            output_rects: Vec::new(),
        };
    }
    let disjoint = clipped.disjoint_bounded();
    let region = if disjoint.overflowed {
        EffectRegion::from_rect(capture_domain)
    } else {
        disjoint.region
    };
    let output_rects = effect_capture_output_rects(&region, Some(capture_domain), output_size);
    CaptureMaterializationPlan {
        region,
        output_rects,
    }
}

#[cfg(test)]
pub(crate) fn checkpoint_update_rects_for_test(
    frame_damage: &EffectRegion,
    capture_domain: oblivion_one::effects::EffectRect,
    output_size: (u32, u32),
    target: &oblivion_one::effects::GraphTexturePlan,
) -> (Vec<OutputRect>, Vec<OutputRect>) {
    let plan = checkpoint_update_materialization_plan(frame_damage, capture_domain, output_size);
    let texture_rects = plan.texture_rects(target);
    (plan.output_rects, texture_rects)
}

pub(super) fn effect_rect_to_texture_rect(
    rect: oblivion_one::effects::EffectRect,
    target: &oblivion_one::effects::GraphTexturePlan,
    framebuffer_origin: OutputFramebufferOrigin,
) -> Option<OutputRect> {
    let coverage = logical_rect_to_physical_coverage(rect, target)?;
    let width = coverage.width();
    let height = coverage.height();
    let y = match target.origin {
        oblivion_one::effects::GraphTextureOrigin::BottomLeft => match target.source {
            GraphTextureSource::Output => match framebuffer_origin {
                OutputFramebufferOrigin::BottomLeft => {
                    target.height.saturating_sub(coverage.bottom)
                }
                OutputFramebufferOrigin::TopLeftScanout => coverage.top,
            },
            _ => target.height.saturating_sub(coverage.bottom),
        },
    };
    Some(OutputRect::new(
        i32::try_from(coverage.left).ok()?,
        i32::try_from(y).ok()?,
        width as u32,
        height as u32,
    ))
}
