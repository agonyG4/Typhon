use super::*;
use crate::native_output::kms_worker::KmsCommitWorkerTransport;
use oblivion_one::effects::{
    EffectRect, EffectRegion, EffectRegistryGeneration, effect_output_influence_region,
};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use oblivion_one::compositor::{
    AnimationTime, ClientCursorRenderState, DecorationRenderInstance, DecorationSceneSnapshot,
    DesktopVisualState, FrameEffectSceneInput, FullscreenRenderPlanMetrics, PointerWarpOrigin,
    PresentationFrameSnapshot, PresentationSceneSample, PresentedCanonicalSceneSnapshot,
    ResolvedEffectScene, SceneNodeId, SpecialWorkspaceDim, SpecialWorkspacePresentationSample,
    SurfacePlacement, SurfaceResourceSyncState, WallpaperEcho, WindowExitFrameEvidence,
    WorkspacePresentationSample,
};
use oblivion_one::presentation_animation::{
    PresentationClip, PresentationClipRect, PresentationGroupClip, PresentationGroupOpacity,
    PresentationOpacity,
};
use oblivion_one::window_lifecycle_animation::{LifecycleFrameSnapshot, LifecycleSceneSample};

use super::frame_scene_identity::{
    assert_surface_owner_alignment, assert_surface_scene_node_alignment,
    filter_surface_scene_nodes_with_owners, finalize_snapshot,
};
use super::head_viewport::{NativeHeadViewport, retain_aligned, translate_frame_surfaces};
use super::planner::CursorServiceOpportunity;
use super::window_exit_frame::resolve_window_exit_frame_parts;

static EFFECT_OWNER_DIAGNOSTICS_ENABLED: OnceLock<bool> = OnceLock::new();
static MISSING_PRESENTATION_OWNER_DIAGNOSTICS: AtomicU64 = AtomicU64::new(0);
static MISSING_EFFECT_PROGRAM_DIAGNOSTICS: AtomicU64 = AtomicU64::new(0);

pub(super) fn initialize_effect_owner_diagnostics() {
    let _ = EFFECT_OWNER_DIAGNOSTICS_ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_EFFECT_OWNER_DIAGNOSTICS").is_some_and(|value| value == "1")
    });
}

fn effect_owner_diagnostics_enabled() -> bool {
    EFFECT_OWNER_DIAGNOSTICS_ENABLED
        .get()
        .copied()
        .unwrap_or(false)
}

fn record_effect_diagnostic(enabled: bool, occurrences: &AtomicU64) {
    if enabled {
        occurrences.fetch_add(1, Ordering::Relaxed);
    }
}

fn take_effect_diagnostic_occurrences(occurrences: &AtomicU64) -> u64 {
    occurrences.swap(0, Ordering::Relaxed)
}

pub(super) fn dump_effect_owner_diagnostics() {
    if !effect_owner_diagnostics_enabled() {
        return;
    }
    let missing_owner = take_effect_diagnostic_occurrences(&MISSING_PRESENTATION_OWNER_DIAGNOSTICS);
    let missing_program = take_effect_diagnostic_occurrences(&MISSING_EFFECT_PROGRAM_DIAGNOSTICS);
    if missing_owner > 0 {
        eprintln!(
            "native effects: effect anchors without presentation animation owners occurrences={missing_owner}; physical effect damage remains tracked"
        );
    }
    if missing_program > 0 {
        eprintln!(
            "native effects: resolved programs missing from the captured registry generation occurrences={missing_program}; output bounds used for presentation damage"
        );
    }
}

#[cfg(test)]
use super::frame_scene_identity::{
    note_identity_computation, note_snapshot_finalization, note_snapshot_owned_clone,
};

#[derive(Debug)]
pub(crate) struct ResolvedNativeFrameScene<'a> {
    pub(crate) window_preview: Option<oblivion_one::compositor::WindowPreviewImage>,
    pub(crate) surfaces: Cow<'a, [RenderableSurface]>,
    pub(crate) surface_scene_node_ids: Cow<'a, [SceneNodeId]>,
    pub(crate) presentation_owner_root_surface_ids: Cow<'a, [u32]>,
    pub(crate) decorations: Vec<DecorationRenderInstance>,
    pub(crate) window_corners: Vec<oblivion_one::window_corners::WindowCornerMask>,
    pub(crate) window_shadow_style: Option<oblivion_one::window_shadows::WindowShadowStyle>,
    pub(crate) popup_surface_ids: Cow<'a, [u32]>,
    pub(crate) external_overlay_surface_ids: Vec<u32>,
    pub(crate) special_workspace_dim: SpecialWorkspaceDim,
    pub(crate) wallpaper_echo: Option<WallpaperEcho>,
    pub(crate) resize_morphs: Vec<oblivion_one::compositor::ResizeMorphSample>,
    pub(crate) render_generation: u64,
    pub(crate) visibility: FullscreenRenderPlanMetrics,
    pub(crate) snapshot: NativeSceneSnapshot,
    pub(crate) canonical_scene_evidence: Option<PresentedCanonicalSceneSnapshot>,
    pub(crate) scene_identity_signature: u64,
    pub(crate) workspace_presentation_sample: Option<WorkspacePresentationSample>,
    pub(crate) special_workspace_presentation: Option<SpecialWorkspacePresentationSample>,
    pub(crate) effects: ResolvedEffectScene,
    pub(crate) effect_scene_resolution_ns: Option<u64>,
    pub(crate) effect_scene_visible_instances: usize,
    pub(crate) presentation: PresentationSceneSample,
    pub(crate) presentation_snapshot: PresentationFrameSnapshot,
    pub(crate) lifecycle: LifecycleSceneSample,
    pub(crate) lifecycle_marker_insertions: Vec<(
        oblivion_one::presentation_animation::PresentationRetainedVisualIdentity,
        usize,
    )>,
    pub(crate) lifecycle_surfaces: Vec<RenderableSurface>,
    pub(crate) lifecycle_decorations: Vec<DecorationRenderInstance>,
    pub(crate) lifecycle_snapshot: LifecycleFrameSnapshot,
    pub(crate) window_exit_evidence: Vec<WindowExitFrameEvidence>,
}

pub(super) fn translate_workspace_frame_surfaces<'a>(
    surfaces: Cow<'a, [RenderableSurface]>,
    presentation_owner_roots: &[u32],
    translations_by_owner_root: &HashMap<u32, (f64, f64)>,
) -> Cow<'a, [RenderableSurface]> {
    assert_eq!(
        surfaces.len(),
        presentation_owner_roots.len(),
        "workspace presentation owner roots must remain aligned with frame surfaces"
    );
    if translations_by_owner_root.is_empty() {
        return surfaces;
    }

    let origins = oblivion_one::compositor::surface_origins(surfaces.as_ref());
    let mut translated_origins = HashMap::with_capacity(surfaces.len());
    for (index, (surface, owner_root)) in surfaces
        .iter()
        .zip(presentation_owner_roots.iter().copied())
        .enumerate()
    {
        let Some((translation_x, translation_y)) = translations_by_owner_root.get(&owner_root)
        else {
            continue;
        };
        let Some((origin_x, origin_y)) = origins.get(index).copied() else {
            continue;
        };
        translated_origins.insert(
            surface.surface_id,
            (
                origin_x.saturating_add(translation_x.round() as i32),
                origin_y.saturating_add(translation_y.round() as i32),
            ),
        );
    }
    if translated_origins.is_empty() {
        return surfaces;
    }

    let mut translated = surfaces.to_vec();
    for (surface, owner_root) in translated
        .iter_mut()
        .zip(presentation_owner_roots.iter().copied())
    {
        if !translations_by_owner_root.contains_key(&owner_root) {
            continue;
        }
        let Some((origin_x, origin_y)) = translated_origins.get(&surface.surface_id).copied()
        else {
            continue;
        };
        let parent_surface_id = surface.placement.parent_surface_id.or_else(|| {
            surface
                .render_placement
                .and_then(|placement| placement.parent_surface_id)
        });
        surface.render_placement = Some(match parent_surface_id {
            Some(parent_surface_id) => {
                let parent_origin =
                    translated_origins
                        .get(&parent_surface_id)
                        .copied()
                        .or_else(|| {
                            surfaces
                                .iter()
                                .position(|candidate| candidate.surface_id == parent_surface_id)
                                .and_then(|index| origins.get(index).copied())
                        });
                if let Some((parent_x, parent_y)) = parent_origin {
                    SurfacePlacement::subsurface(
                        parent_surface_id,
                        origin_x.saturating_sub(parent_x).saturating_sub(surface.x),
                        origin_y.saturating_sub(parent_y).saturating_sub(surface.y),
                    )
                } else {
                    SurfacePlacement::absolute_root_at(
                        origin_x.saturating_sub(surface.x),
                        origin_y.saturating_sub(surface.y),
                    )
                }
            }
            None => SurfacePlacement::absolute_root_at(
                origin_x.saturating_sub(surface.x),
                origin_y.saturating_sub(surface.y),
            ),
        });
    }
    Cow::Owned(translated)
}

fn intersect_presentation_clip_rects(
    left: PresentationClipRect,
    right: PresentationClipRect,
) -> PresentationClipRect {
    let x = left.x().max(right.x());
    let y = left.y().max(right.y());
    let right_edge = (left.x() + left.width()).min(right.x() + right.width());
    let bottom_edge = (left.y() + left.height()).min(right.y() + right.height());
    PresentationClipRect::new(x, y, (right_edge - x).max(0.0), (bottom_edge - y).max(0.0))
        .expect("intersecting finite presentation clips remains finite")
}

/// Sampled presence of each special workspace window that is still
/// animating, keyed by presentation owner root. Settled windows are omitted.
fn special_presence_by_owner_root(
    sample: Option<&SpecialWorkspacePresentationSample>,
    special_by_owner_root: &HashMap<u32, oblivion_one::wm::SpecialWorkspaceId>,
) -> HashMap<u32, f64> {
    let Some(sample) = sample else {
        return HashMap::new();
    };
    special_by_owner_root
        .iter()
        .filter_map(|(&owner_root, &special)| {
            let presence = sample.presence_of(special)?;
            (presence != 1.0).then_some((owner_root, presence))
        })
        .collect()
}

/// Multiplies each animating special window's presence into its group opacity.
/// Existing window open or close opacity on the same root is kept and scaled.
fn merge_special_workspace_opacities(
    server: &OwnCompositorServer,
    presentation: &mut PresentationSceneSample,
    presence_by_owner_root: &HashMap<u32, f64>,
) {
    for (&root_surface_id, &presence) in presence_by_owner_root {
        // 1 is shown; 0 and 2 are hidden on either side.
        let opacity_value = (1.0 - (1.0 - presence).abs()).clamp(0.0, 1.0);
        if let Some(existing) = presentation
            .opacities
            .iter_mut()
            .find(|entry| entry.root_surface_id == root_surface_id)
        {
            existing.opacity = PresentationOpacity::new(existing.opacity.get() * opacity_value)
                .unwrap_or(PresentationOpacity::TRANSPARENT);
        } else if let (Some(scene_node_id), Some(opacity)) = (
            server.presentation_scene_node_id_for_root(root_surface_id),
            PresentationOpacity::new(opacity_value),
        ) {
            presentation.opacities.push(PresentationGroupOpacity {
                scene_node_id,
                root_surface_id,
                opacity,
                transition: None,
            });
        }
    }
    presentation
        .opacities
        .sort_unstable_by_key(|opacity| opacity.root_surface_id);
}

fn merge_lock_scenery_opacities(
    presentation: &mut PresentationSceneSample,
    groups: &HashMap<u32,(SceneNodeId,f64)>,
) {
    for (&root_surface_id,&(scene_node_id,value)) in groups {
        let opacity = value.clamp(0.0,1.0);
        if let Some(existing) = presentation.opacities.iter_mut().find(|entry| entry.root_surface_id == root_surface_id) {
            existing.opacity = PresentationOpacity::new(existing.opacity.get()*opacity)
                .unwrap_or(PresentationOpacity::TRANSPARENT);
        } else if let Some(opacity) = PresentationOpacity::new(opacity) {
            presentation.opacities.push(PresentationGroupOpacity {
                scene_node_id, root_surface_id, opacity, transition: None,
            });
        }
    }
    presentation.opacities.sort_unstable_by_key(|opacity| opacity.root_surface_id);
}

fn merge_workspace_presentation_clips(
    presentation: &mut PresentationSceneSample,
    workspace_clips_by_owner_root: &HashMap<u32, (SceneNodeId, PresentationClipRect)>,
) {
    for (&root_surface_id, &(scene_node_id, workspace_clip)) in workspace_clips_by_owner_root {
        if let Some(existing) = presentation
            .clips
            .iter_mut()
            .find(|clip| clip.root_surface_id == root_surface_id)
        {
            let presented_clip = existing
                .presented_clip
                .map(|clip| intersect_presentation_clip_rects(clip, workspace_clip))
                .unwrap_or(workspace_clip);
            let clip = match existing.clip {
                PresentationClip::Rect(clip) => {
                    intersect_presentation_clip_rects(clip, workspace_clip)
                }
                PresentationClip::Unbounded => workspace_clip,
            };
            existing.clip = PresentationClip::Rect(clip);
            existing.presented_clip = Some(presented_clip);
        } else {
            presentation.clips.push(PresentationGroupClip {
                scene_node_id,
                root_surface_id,
                clip: PresentationClip::Rect(workspace_clip),
                presented_clip: Some(workspace_clip),
                transition: None,
            });
        }
    }
    presentation
        .clips
        .sort_unstable_by_key(|clip| clip.root_surface_id);
}

fn freeze_presentation_effect_influences(
    effects: &ResolvedEffectScene,
    registry_generation: &EffectRegistryGeneration,
    output_bounds: EffectRect,
    owner_for_surface: impl FnMut(u32) -> Option<(SceneNodeId, u32)>,
) -> Vec<crate::native_output::output::NativePresentationEffectInfluenceSnapshot> {
    freeze_presentation_effect_influences_with_diagnostics(
        effects,
        registry_generation,
        output_bounds,
        effect_owner_diagnostics_enabled(),
        &MISSING_PRESENTATION_OWNER_DIAGNOSTICS,
        &MISSING_EFFECT_PROGRAM_DIAGNOSTICS,
        owner_for_surface,
    )
}

fn freeze_presentation_effect_influences_with_diagnostics(
    effects: &ResolvedEffectScene,
    registry_generation: &EffectRegistryGeneration,
    output_bounds: EffectRect,
    diagnostics_enabled: bool,
    missing_owner_diagnostics: &AtomicU64,
    missing_program_diagnostics: &AtomicU64,
    mut owner_for_surface: impl FnMut(u32) -> Option<(SceneNodeId, u32)>,
) -> Vec<crate::native_output::output::NativePresentationEffectInfluenceSnapshot> {
    let mut influences =
        Vec::<crate::native_output::output::NativePresentationEffectInfluenceSnapshot>::new();

    for instance in &effects.instances {
        let surface_id = match instance.anchor {
            oblivion_one::compositor::EffectAnchor::BeforeSurface(surface_id)
            | oblivion_one::compositor::EffectAnchor::ReplaceSurface(surface_id)
            | oblivion_one::compositor::EffectAnchor::AfterSurface(surface_id) => surface_id,
            oblivion_one::compositor::EffectAnchor::OutputPostProcess => continue,
        };
        let Some((scene_node_id, root_surface_id)) = owner_for_surface(surface_id) else {
            // Presentation influence records exist only for window-group
            // animation transforms. Keep non-window and stale anchors out of
            // that ownership map; physical effect damage was frozen separately.
            record_effect_diagnostic(diagnostics_enabled, missing_owner_diagnostics);
            continue;
        };
        let region = match registry_generation.effect_for_program(instance.program) {
            Some(effect) => effect_output_influence_region(
                effect.program.aggregate_footprint,
                &instance.region,
                output_bounds,
            ),
            None => {
                record_effect_diagnostic(diagnostics_enabled, missing_program_diagnostics);
                EffectRegion::from_rect(output_bounds)
            }
        };

        if let Some(existing) = influences
            .iter_mut()
            .find(|influence| influence.scene_node_id == scene_node_id)
        {
            debug_assert_eq!(existing.presentation_owner_root_surface_id, root_surface_id);
            existing.region = existing.region.union(&region);
        } else {
            influences.push(
                crate::native_output::output::NativePresentationEffectInfluenceSnapshot {
                    scene_node_id,
                    presentation_owner_root_surface_id: root_surface_id,
                    region,
                },
            );
        }
    }

    influences.sort_unstable_by_key(|influence| influence.scene_node_id);
    influences
}

#[cfg(test)]
mod presentation_effect_influence_tests {
    use super::*;
    use oblivion_one::compositor::{
        EffectAnchor, EffectAnchorScope, EffectSceneOrder, ResolvedEffectInstance,
    };
    use oblivion_one::effects::{
        EffectFrameDemand, EffectInstanceId, EffectParameterBlock, EffectProgramId,
        EffectRegistryGeneration,
    };
    use std::sync::atomic::AtomicU64;

    fn instance(
        id: u64,
        program: EffectProgramId,
        anchor: EffectAnchor,
        rect: EffectRect,
    ) -> ResolvedEffectInstance {
        ResolvedEffectInstance {
            stable_backdrop_signature: None,
            composite_opacity: None,
            id: EffectInstanceId::new(id).expect("test instance id"),
            program,
            anchor,
            region: EffectRegion::from_rect(rect),
            target_bounds: rect,
            parameter_block: EffectParameterBlock::default(),
            coverage: None,
            signature: id,
            frame_demand: EffectFrameDemand::OnDamage,
            visual_group: None,
            anchor_scope: EffectAnchorScope::Surface,
            backdrop_reuse: oblivion_one::compositor::EffectBackdropReuse::Exact,
            scene_order: EffectSceneOrder::for_anchor(anchor),
        }
    }

    #[test]
    fn owned_effects_merge_by_scene_node_and_postprocess_is_excluded() {
        let generation = EffectRegistryGeneration::with_builtin_background_blur();
        let program = oblivion_one::effects::builtin_background_blur_program_id();
        let owner = SceneNodeId::from_raw(7).expect("WindowGroup node");
        let output_bounds = EffectRect::new(0, 0, 400, 300).expect("output bounds");
        let first_rect = EffectRect::new(50, 50, 30, 30).expect("first effect");
        let second_rect = EffectRect::new(200, 100, 20, 20).expect("second effect");
        let post_rect = EffectRect::new(300, 200, 40, 30).expect("postprocess effect");
        let effects = ResolvedEffectScene::new(
            1,
            vec![
                instance(1, program, EffectAnchor::BeforeSurface(10), first_rect),
                instance(2, program, EffectAnchor::AfterSurface(11), second_rect),
                instance(3, program, EffectAnchor::OutputPostProcess, post_rect),
            ],
        );

        let mut resolved_surfaces = Vec::new();
        let influences = freeze_presentation_effect_influences(
            &effects,
            &generation,
            output_bounds,
            |surface_id| {
                resolved_surfaces.push(surface_id);
                match surface_id {
                    10 | 11 => Some((owner, 70)),
                    _ => None,
                }
            },
        );

        let footprint = generation
            .effect_for_program(program)
            .expect("registered builtin effect")
            .program
            .aggregate_footprint;
        let expected = effect_output_influence_region(
            footprint,
            &EffectRegion::from_rect(first_rect),
            output_bounds,
        )
        .union(&effect_output_influence_region(
            footprint,
            &EffectRegion::from_rect(second_rect),
            output_bounds,
        ));
        assert_eq!(influences.len(), 1);
        assert_eq!(influences[0].scene_node_id, owner);
        assert_eq!(influences[0].presentation_owner_root_surface_id, 70);
        assert_eq!(influences[0].region, expected);
        assert_eq!(resolved_surfaces, [10, 11]);
    }

    #[test]
    fn missing_program_uses_bounded_output_influence_for_its_owner() {
        let generation = EffectRegistryGeneration::empty();
        let owner = SceneNodeId::from_raw(7).expect("WindowGroup node");
        let output_bounds = EffectRect::new(0, 0, 400, 300).expect("output bounds");
        let effects = ResolvedEffectScene::new(
            1,
            vec![instance(
                1,
                EffectProgramId::new(777).expect("missing program id"),
                EffectAnchor::ReplaceSurface(10),
                EffectRect::new(50, 50, 30, 30).expect("effect"),
            )],
        );

        let influences =
            freeze_presentation_effect_influences(&effects, &generation, output_bounds, |_| {
                Some((owner, 70))
            });

        assert_eq!(influences.len(), 1);
        assert_eq!(influences[0].region, EffectRegion::from_rect(output_bounds));
        assert_eq!(influences[0].presentation_owner_root_surface_id, 70);
    }

    #[test]
    fn effect_without_presentation_owner_keeps_physical_damage() {
        let generation = EffectRegistryGeneration::with_builtin_background_blur();
        let program = oblivion_one::effects::builtin_background_blur_program_id();
        let output_bounds = EffectRect::new(0, 0, 400, 300).expect("output bounds");
        let rect = EffectRect::new(50, 50, 30, 30).expect("effect region");
        let effects = ResolvedEffectScene::new(
            1,
            vec![instance(1, program, EffectAnchor::BeforeSurface(10), rect)],
        );

        let influences =
            freeze_presentation_effect_influences(&effects, &generation, output_bounds, |_| None);
        let physical_damage = freeze_native_effect_damage(&effects, &generation, output_bounds);

        assert!(influences.is_empty());
        assert_eq!(physical_damage.instances.len(), 1);
        assert_eq!(
            physical_damage.instances[0].region,
            EffectRegion::from_rect(rect)
        );
        assert!(!physical_damage.conservative_full);
    }

    #[test]
    fn effect_diagnostic_counters_are_disabled_and_drained_once() {
        let disabled_count = AtomicU64::new(0);
        record_effect_diagnostic(false, &disabled_count);
        assert_eq!(disabled_count.load(Ordering::Relaxed), 0);

        let enabled_count = AtomicU64::new(0);
        record_effect_diagnostic(true, &enabled_count);
        record_effect_diagnostic(true, &enabled_count);
        assert_eq!(take_effect_diagnostic_occurrences(&enabled_count), 2);
        assert_eq!(take_effect_diagnostic_occurrences(&enabled_count), 0);
    }

    #[test]
    fn unchanged_missing_owner_effect_is_bounded_over_ten_thousand_frames() {
        const FRAME_COUNT: u64 = 10_000;

        let generation = EffectRegistryGeneration::with_builtin_background_blur();
        let program = oblivion_one::effects::builtin_background_blur_program_id();
        let output_bounds = EffectRect::new(0, 0, 400, 300).expect("output bounds");
        let rect = EffectRect::new(50, 50, 30, 30).expect("effect region");
        let effects = ResolvedEffectScene::new(
            1,
            vec![instance(1, program, EffectAnchor::BeforeSurface(10), rect)],
        );
        let missing_owner_count = AtomicU64::new(0);
        let missing_program_count = AtomicU64::new(0);

        for _ in 0..FRAME_COUNT {
            let influences = freeze_presentation_effect_influences_with_diagnostics(
                &effects,
                &generation,
                output_bounds,
                true,
                &missing_owner_count,
                &missing_program_count,
                |_| None,
            );
            assert!(influences.is_empty());

            let physical_damage = freeze_native_effect_damage(&effects, &generation, output_bounds);
            assert_eq!(physical_damage.instances.len(), 1);
            assert_eq!(
                physical_damage.instances[0].region,
                EffectRegion::from_rect(rect)
            );
            assert!(!physical_damage.conservative_full);
        }

        assert_eq!(missing_owner_count.load(Ordering::Relaxed), FRAME_COUNT);
        assert_eq!(missing_program_count.load(Ordering::Relaxed), 0);
        assert_eq!(
            take_effect_diagnostic_occurrences(&missing_owner_count),
            FRAME_COUNT
        );
        assert_eq!(take_effect_diagnostic_occurrences(&missing_owner_count), 0);
    }
}

impl<'a> ResolvedNativeFrameScene<'a> {
    pub(crate) fn for_window_preview(
        server: &'a OwnCompositorServer,
        source: oblivion_one::compositor::WindowPreviewSource,
    ) -> ResolvedNativeFrameScene<'static> {
        // Start from an empty capture scene: no wallpaper, occluding windows,
        // lifecycle replay, workspace transforms, or unrelated effects.
        let mut scene = Self::for_synchronous_output_reconfiguration(server).into_owned();
        scene.window_preview = Some(oblivion_one::compositor::WindowPreviewImage {
            width: source.width,
            height: source.height,
            retained_resource: source.retained_resource,
            retained_frame_uv: source.retained_frame_uv,
        });
        scene.presentation_owner_root_surface_ids =
            Cow::Owned(vec![source.root_surface_id; source.surfaces.len()]);
        scene.surfaces = Cow::Owned(source.surfaces);
        scene.surface_scene_node_ids = Cow::Owned(source.scene_node_ids);
        scene
    }

    /// A synchronous modeset candidate is a conservative transition frame.
    /// It contains no client surfaces, lifecycle sample, retained-window
    /// evidence, or presentation animation. That keeps the new-size framebuffer
    /// independent of the still-authoritative old logical output geometry and
    /// leaves every live client presentation obligation for the next ordinary
    /// frame after the KMS commit.
    pub(crate) fn for_synchronous_output_reconfiguration(server: &'a OwnCompositorServer) -> Self {
        let mut scene = Self::from_server(server);
        let output_id = scene.presentation.output_id;
        let sampled_at = scene.presentation.sampled_at;
        let sample_time_source = scene.presentation.sample_time_source;
        let presentation =
            PresentationSceneSample::empty_for_output(output_id, sampled_at, sample_time_source);
        let lifecycle = LifecycleSceneSample {
            sampled_at,
            samples: Vec::new(),
            minimized_visual_resource_payload_ids: Vec::new(),
        };

        scene.surfaces = Cow::Owned(Vec::new());
        scene.surface_scene_node_ids = Cow::Owned(Vec::new());
        scene.presentation_owner_root_surface_ids = Cow::Owned(Vec::new());
        scene.decorations.clear();
        scene.window_corners.clear();
        scene.window_shadow_style = None;
        scene.popup_surface_ids = Cow::Owned(Vec::new());
        scene.external_overlay_surface_ids.clear();
        scene.special_workspace_dim = SpecialWorkspaceDim::default();
        scene.wallpaper_echo = None;
        scene.resize_morphs.clear();
        scene.visibility = FullscreenRenderPlanMetrics::default();
        scene.snapshot = NativeSceneSnapshot::default();
        scene.canonical_scene_evidence = None;
        scene.scene_identity_signature = 0;
        scene.workspace_presentation_sample = None;
        scene.special_workspace_presentation = None;
        scene.effects = ResolvedEffectScene::default();
        scene.presentation = presentation;
        scene.presentation_snapshot = PresentationFrameSnapshot::from_sample(&scene.presentation);
        scene.lifecycle = lifecycle;
        scene.lifecycle_marker_insertions.clear();
        scene.lifecycle_surfaces = Vec::new();
        scene.lifecycle_decorations = Vec::new();
        scene.lifecycle_snapshot = LifecycleFrameSnapshot::from_sample(&scene.lifecycle);
        scene.window_exit_evidence.clear();
        scene
    }

    pub(crate) fn from_server(server: &'a OwnCompositorServer) -> Self {
        let (at, source) = AnimationTime::monotonic_now().map_or(
            (
                AnimationTime::from_nanos(0),
                oblivion_one::compositor::PresentationSampleTimeSource::ZeroFallback,
            ),
            |at| {
                (
                    at,
                    oblivion_one::compositor::PresentationSampleTimeSource::MonotonicFallback,
                )
            },
        );
        Self::from_server_at_with_source(server, at, source)
    }

    #[allow(dead_code)]
    pub(crate) fn from_server_at(server: &'a OwnCompositorServer, at: AnimationTime) -> Self {
        Self::from_server_at_with_source(
            server,
            at,
            oblivion_one::compositor::PresentationSampleTimeSource::MonotonicFallback,
        )
    }

    pub(crate) fn from_server_at_with_source(
        server: &'a OwnCompositorServer,
        at: AnimationTime,
        sample_time_source: oblivion_one::compositor::PresentationSampleTimeSource,
    ) -> Self {
        let lifecycle = server.lifecycle_scene_sample_at(at);
        Self::from_server_at_with_lifecycle(server, at, sample_time_source, lifecycle)
    }

    fn from_server_at_with_lifecycle(
        server: &'a OwnCompositorServer,
        at: AnimationTime,
        sample_time_source: oblivion_one::compositor::PresentationSampleTimeSource,
        lifecycle: LifecycleSceneSample,
    ) -> Self {
        let (canonical_surfaces, canonical_scene_nodes, fullscreen_plan, visibility) =
            server.native_frame_renderable_surfaces_with_scene_nodes_and_composition_plan();
        let head_viewport = server
            .presenting_output_viewport()
            .and_then(NativeHeadViewport::from_logical_rect);
        let overview = server.workspace_overview_on_presenting_output();
        let workspace_frame_scene = server.workspace_frame_presentation_scene_at(at);
        let workspace_presentation_sample = workspace_frame_scene
            .as_ref()
            .and_then(|scene| scene.workspace_sample.clone());
        let special_workspace_presentation = workspace_frame_scene
            .as_ref()
            .and_then(|scene| scene.special_sample.clone());
        let special_by_owner_root = workspace_frame_scene
            .as_ref()
            .map(|scene| scene.special_by_owner_root.clone())
            .unwrap_or_default();
        let workspace_by_owner_root = workspace_frame_scene
            .as_ref()
            .map(|scene| scene.workspace_by_owner_root.clone())
            .unwrap_or_default();
        let mut workspace_translations_by_owner_root = workspace_presentation_sample
            .as_ref()
            .map(|sample| {
                workspace_by_owner_root
                    .iter()
                    .filter_map(|(&owner_root, workspace)| {
                        sample
                            .participants
                            .iter()
                            .find(|participant| participant.workspace == *workspace)
                            .map(|participant| {
                                (
                                    owner_root,
                                    (participant.translation_x, participant.translation_y),
                                )
                            })
                    })
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        let mut special_presence_by_owner_root = special_presence_by_owner_root(
            special_workspace_presentation.as_ref(),
            &special_by_owner_root,
        );
        let special_translations_by_owner_root = special_presence_by_owner_root
            .iter()
            .map(|(&owner_root, &presence)| {
                (
                    owner_root,
                    server.special_workspace_slide_translation(presence),
                )
            })
            .collect::<HashMap<_, _>>();
        workspace_translations_by_owner_root.extend(
            special_translations_by_owner_root
                .iter()
                .map(|(&owner_root, &translation)| (owner_root, translation)),
        );
        // With the wallpaper slide on, the wallpaper follows the first
        // participant and an echo fills the second participant's cell.
        let wallpaper_echo = workspace_presentation_sample
            .as_ref()
            .and_then(|sample| match sample.participants.as_slice() {
                [first, second] => Some((*first, *second)),
                _ => None,
            })
            .and_then(|(first, second)| {
                let owner_roots = server.sliding_wallpaper_roots();
                if owner_roots.is_empty() {
                    return None;
                }
                for &root in &owner_roots {
                    workspace_translations_by_owner_root
                        .insert(root, (first.translation_x, first.translation_y));
                }
                Some(WallpaperEcho {
                    owner_roots,
                    offset_x: second.translation_x - first.translation_x,
                })
            });
        let mut workspace_clips_by_owner_root = workspace_presentation_sample
            .as_ref()
            .map(|sample| {
                workspace_by_owner_root
                    .iter()
                    .filter_map(|(&owner_root, workspace)| {
                        let participant = sample
                            .participants
                            .iter()
                            .find(|participant| participant.workspace == *workspace)?;
                        let clip = PresentationClipRect::new(
                            participant.logical_cell_clip.x,
                            participant.logical_cell_clip.y,
                            participant.logical_cell_clip.width,
                            participant.logical_cell_clip.height,
                        )?;
                        let scene_node_id =
                            server.presentation_scene_node_id_for_root(owner_root)?;
                        Some((owner_root, (scene_node_id, clip)))
                    })
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        let canonical_owner_roots = Cow::Owned(
            canonical_surfaces
                .iter()
                .map(|surface| server.presentation_owner_root_for_surface(surface.surface_id))
                .collect::<Vec<_>>(),
        );
        let lifecycle_surfaces = server.lifecycle_renderable_surfaces(&lifecycle);
        let lifecycle_decorations =
            server.lifecycle_decoration_render_instances(&lifecycle, &lifecycle_surfaces);
        let restore_suppressed_roots = lifecycle
            .samples
            .iter()
            .filter(|lamp| {
                lamp.direction
                    == oblivion_one::window_lifecycle_animation::LifecycleDirection::Restore
            })
            .map(|lamp| lamp.root_surface_id)
            .collect::<HashSet<_>>();
        let (canonical_surfaces, canonical_scene_nodes, canonical_owner_roots) =
            if restore_suppressed_roots.is_empty() {
                (
                    canonical_surfaces,
                    canonical_scene_nodes,
                    canonical_owner_roots,
                )
            } else {
                filter_surface_scene_nodes_with_owners(
                    canonical_surfaces,
                    canonical_scene_nodes,
                    canonical_owner_roots,
                    |surface| {
                        !restore_suppressed_roots.contains(
                            &server.lifecycle_root_surface_for_surface(surface.surface_id),
                        )
                    },
                )
            };
        assert_surface_scene_node_alignment(
            canonical_surfaces.as_ref(),
            canonical_scene_nodes.as_ref(),
        );
        assert_surface_owner_alignment(canonical_surfaces.as_ref(), canonical_owner_roots.as_ref());
        let semantic_owner_roots = canonical_owner_roots.clone();
        let semantic_canonical_surface_ids = canonical_surfaces
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<HashSet<_>>();
        let (frame_surfaces, frame_scene_nodes, frame_owner_roots, frame_popup_surface_ids) =
            if let Some(frame_scene) = workspace_frame_scene {
                let (surfaces, scene_nodes, owner_roots) = filter_surface_scene_nodes_with_owners(
                    Cow::Owned(frame_scene.surfaces),
                    Cow::Owned(frame_scene.scene_node_ids),
                    Cow::Owned(frame_scene.presentation_owner_root_surface_ids),
                    |surface| {
                        !restore_suppressed_roots.contains(
                            &server.lifecycle_root_surface_for_surface(surface.surface_id),
                        ) && fullscreen_plan.allows_composition_root(
                            server.presentation_owner_root_for_surface(surface.surface_id),
                        )
                    },
                );
                let popup_ids = frame_scene
                    .popup_surface_ids
                    .into_iter()
                    .filter(|surface_id| {
                        !restore_suppressed_roots
                            .contains(&server.lifecycle_root_surface_for_surface(*surface_id))
                            && fullscreen_plan.allows_composition_root(
                                server.presentation_owner_root_for_surface(*surface_id),
                            )
                    })
                    .collect::<Vec<_>>();
                (surfaces, scene_nodes, owner_roots, Cow::Owned(popup_ids))
            } else {
                (
                    canonical_surfaces,
                    canonical_scene_nodes,
                    canonical_owner_roots,
                    Cow::Borrowed(server.popup_surface_ids()),
                )
            };
        assert_surface_scene_node_alignment(frame_surfaces.as_ref(), frame_scene_nodes.as_ref());
        assert_surface_owner_alignment(frame_surfaces.as_ref(), frame_owner_roots.as_ref());
        let exit_parts = resolve_window_exit_frame_parts(
            server,
            &frame_surfaces,
            &frame_scene_nodes,
            &frame_owner_roots,
            at,
            sample_time_source,
        );
        let exits = exit_parts.exits;
        let pending_closes = exit_parts.pending;
        let retained_popup_roots = pending_closes
            .iter()
            .map(|content| content.as_ref())
            .chain(exits.iter().map(|exit| exit.content.as_ref()))
            .flat_map(|content| {
                content
                    .visual_root_surface_ids
                    .iter()
                    .copied()
                    .filter(move |root| *root != content.root_surface_id)
            })
            .collect::<HashSet<_>>();
        let frame_popup_surface_ids = if retained_popup_roots.is_empty() {
            frame_popup_surface_ids
        } else {
            let mut ids = frame_popup_surface_ids.into_owned();
            for root in retained_popup_roots {
                if !ids.contains(&root) {
                    ids.push(root);
                }
            }
            ids.sort_unstable();
            Cow::Owned(ids)
        };
        // A closing window slides with the workspace it closed on.
        if let Some(sample) = workspace_presentation_sample.as_ref() {
            for exit in &exits {
                let Some(workspace) = exit.content.workspace else {
                    continue;
                };
                let Some(participant) = sample
                    .participants
                    .iter()
                    .find(|participant| participant.workspace == workspace)
                else {
                    continue;
                };
                let root = exit.content.root_surface_id;
                workspace_translations_by_owner_root
                    .insert(root, (participant.translation_x, participant.translation_y));
                if let Some(clip) = PresentationClipRect::new(
                    participant.logical_cell_clip.x,
                    participant.logical_cell_clip.y,
                    participant.logical_cell_clip.width,
                    participant.logical_cell_clip.height,
                ) {
                    workspace_clips_by_owner_root.insert(root, (exit.content.scene_node_id, clip));
                }
            }
        }
        // The same for a window closing on a special workspace that slides.
        if let Some(sample) = special_workspace_presentation.as_ref() {
            for exit in &exits {
                if let Some(presence) = exit
                    .content
                    .special
                    .and_then(|special| sample.presence_of(special))
                {
                    workspace_translations_by_owner_root.insert(
                        exit.content.root_surface_id,
                        server.special_workspace_slide_translation(presence),
                    );
                    special_presence_by_owner_root.insert(exit.content.root_surface_id, presence);
                }
            }
        }
        let all_canonical_ordered_surfaces = exit_parts.surfaces;
        let all_canonical_ordered_nodes = exit_parts.scene_nodes;
        let all_canonical_ordered_owners = exit_parts.owner_roots;
        let canonical_frame_surfaces = exit_parts.presented_surfaces.clone();
        let surfaces = translate_workspace_frame_surfaces(
            exit_parts.presented_surfaces,
            all_canonical_ordered_owners.as_ref(),
            &workspace_translations_by_owner_root,
        );
        let mut decorations = exit_parts.decorations;
        for decoration in &mut decorations {
            if let Some((translation_x, translation_y)) =
                workspace_translations_by_owner_root.get(&decoration.root_surface_id())
            {
                *decoration =
                    decoration.translated_by_logical_offset(*translation_x, *translation_y);
            }
        }
        let head_translation = head_viewport.map_or((0, 0), NativeHeadViewport::translation);
        let surfaces = translate_frame_surfaces(surfaces, head_translation);
        if head_translation != (0, 0) {
            let (dx, dy) = head_translation;
            for decoration in &mut decorations {
                *decoration = decoration.translated_by_logical_offset(f64::from(dx), f64::from(dy));
            }
        }
        let targets = exit_parts.targets;
        let mut presentation = exit_parts.presentation;
        merge_workspace_presentation_clips(&mut presentation, &workspace_clips_by_owner_root);
        // The Hyprland slide travels a full output width and, like Hyprland's
        // `slide`, keeps the windows opaque; the short drop fades them.
        if !server.special_workspace_slide_is_opaque() {
            merge_special_workspace_opacities(
                server,
                &mut presentation,
                &special_presence_by_owner_root,
            );
        }
        // Share the native wallpaper timeline with the current scene's
        // group opacity. The locked scene contains only lock surfaces;
        // after authenticated unlock, normal groups can fade in.
        if server.lock_scenery_active() {
            // Layer surfaces (lock, Dock and bar) are not WindowGroups.
            // Use their canonical scene identity rather than the window-only
            // presentation lookup used by the special workspace helper.
            let mut groups = HashMap::new();
            for (&root, &node) in all_canonical_ordered_owners.iter().zip(all_canonical_ordered_nodes.iter()) {
                if let Some(opacity) = server.lock_scenery_group_opacity(root) {
                    groups.entry(root).or_insert((node,opacity));
                }
            }
            merge_lock_scenery_opacities(&mut presentation, &groups);
        }
        let mut canonical_surface_ids = exit_parts
            .canonical_surface_ids
            .into_iter()
            .filter(|surface_id| {
                semantic_canonical_surface_ids.contains(surface_id)
                    || (overview
                        && presentation
                            .transform_for_root(
                                server.presentation_owner_root_for_surface(*surface_id),
                            )
                            .is_some())
            })
            .collect::<HashSet<_>>();
        let canonical_key_by_surface = exit_parts.canonical_key_by_surface;
        // Cull windows this head does not show before anything is derived
        // from the frame surfaces: rendered surfaces take presentation
        // feedback and damage.
        let mut culled_surface_ids = HashSet::new();
        let mut culled_owner_roots = HashSet::new();
        let (
            surfaces,
            all_canonical_ordered_surfaces,
            all_canonical_ordered_nodes,
            all_canonical_ordered_owners,
        ) = match head_viewport {
            Some(viewport) => {
                culled_owner_roots = viewport.culled_owner_roots(
                    surfaces.as_ref(),
                    all_canonical_ordered_owners.as_ref(),
                    &presentation,
                );
                let keep = all_canonical_ordered_owners
                    .iter()
                    .map(|owner_root| !culled_owner_roots.contains(owner_root))
                    .collect::<Vec<_>>();
                culled_surface_ids.extend(
                    surfaces
                        .iter()
                        .zip(&keep)
                        .filter(|(_, keep)| !**keep)
                        .map(|(surface, _)| surface.surface_id),
                );
                canonical_surface_ids.retain(|surface_id| !culled_surface_ids.contains(surface_id));
                decorations.retain(|decoration| {
                    !culled_owner_roots.contains(&decoration.root_surface_id())
                });
                (
                    retain_aligned(surfaces, &keep),
                    retain_aligned(all_canonical_ordered_surfaces, &keep),
                    retain_aligned(all_canonical_ordered_nodes, &keep),
                    retain_aligned(all_canonical_ordered_owners, &keep),
                )
            }
            None => (
                surfaces,
                all_canonical_ordered_surfaces,
                all_canonical_ordered_nodes,
                all_canonical_ordered_owners,
            ),
        };
        let presented_windows = if overview {
            Vec::new()
        } else {
            server.presented_window_geometries_for_targets(&presentation, &targets)
        };
        let lifecycle_snapshot = LifecycleFrameSnapshot::from_sample(&lifecycle);
        let popup_surface_ids = frame_popup_surface_ids;
        let special_workspace_dim = if overview {
            SpecialWorkspaceDim::default()
        } else {
            server.special_workspace_dim(
                at,
                surfaces.as_ref(),
                all_canonical_ordered_owners.as_ref(),
            )
        };
        // Overlay layers are drawn after the effect graph only so they stay
        // above lifecycle animations, window exits and the special-workspace
        // dim. Without those they already end the scene in stack order, and
        // drawing them inline lets a blur on an upper Overlay surface (a
        // context menu over the Launchpad) capture the Overlay surfaces below
        // it instead of compositing before them.
        let external_overlay_surface_ids = if overview
            || !lifecycle.samples.is_empty()
            || !exits.is_empty()
            || (special_workspace_dim.is_active()&&!server.login_reveal_active())
        {
            server.external_overlay_surface_ids(&lifecycle)
        } else {
            Vec::new()
        };
        let lifecycle_marker_insertions = lifecycle_marker_insertions(
            server,
            surfaces.as_ref(),
            all_canonical_ordered_owners.as_ref(),
            &decorations,
            popup_surface_ids.as_ref(),
            &external_overlay_surface_ids,
            &lifecycle,
            semantic_owner_roots.as_ref(),
            &exits,
        );
        let render_generation = server.scene_render_generation();
        let effect_registry_generation = server.trusted_effect_registry().current();
        let effect_scene_started = crate::pointer_debug::cursor_responsiveness_trace_enabled()
            .then(std::time::Instant::now);
        // Resolve effects against the surfaces this frame actually draws.
        // Visual-group order is an index into that list; resolving against the
        // full scene and filtering afterwards numbered a dominant fullscreen
        // owner's blur by the unculled scene, so it sorted after the owner and
        // drew over it once the Super+F animation settled.
        // Effect order (visual group, group and surface order) indexes the
        // surface list it is resolved against, and the renderer derives its
        // groups from the surfaces this head draws: resolve against the same
        // culled list, or effects of a later group land on the wrong window.
        let (effect_surfaces, effect_owner_roots) = if culled_owner_roots.is_empty() {
            (
                Cow::Borrowed(frame_surfaces.as_ref()),
                Cow::Borrowed(frame_owner_roots.as_ref()),
            )
        } else {
            let (surfaces, owners): (Vec<_>, Vec<_>) = frame_surfaces
                .iter()
                .zip(frame_owner_roots.iter())
                .filter(|(_, owner_root)| !culled_owner_roots.contains(*owner_root))
                .map(|(surface, owner_root)| (surface.clone(), *owner_root))
                .unzip();
            (Cow::Owned(surfaces), Cow::Owned(owners))
        };
        let frame_effect_source = FrameEffectSceneInput {
            surfaces: effect_surfaces.as_ref(),
            popup_surface_ids: popup_surface_ids.as_ref(),
            presentation_owner_roots: effect_owner_roots.as_ref(),
            workspace_by_owner_root: &workspace_by_owner_root,
            workspace_sample: workspace_presentation_sample.as_ref(),
            special_translations_by_owner_root: (!special_translations_by_owner_root.is_empty())
                .then_some(&special_translations_by_owner_root),
            special_workspace_dim: if overview {
                SpecialWorkspaceDim::default()
            } else {
                special_workspace_dim
            },
            output_size: server.output_dimensions(),
        };
        let canonical_effects = server.resolved_effect_scene_for_workspace_frame_with_lifecycle(
            &frame_effect_source,
            &presentation,
            &fullscreen_plan,
            &lifecycle,
        );
        let effect_scene_resolution_ns = effect_scene_started
            .map(|started| started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64);
        let effect_scene_visible_instances = canonical_effects.instances.len();
        let exit_surface_ids = exits
            .iter()
            .flat_map(|exit| {
                exit.content
                    .surfaces
                    .iter()
                    .map(|surface| surface.surface_id)
            })
            .chain(
                pending_closes
                    .iter()
                    .flat_map(|content| content.surfaces.iter().map(|surface| surface.surface_id)),
            )
            .collect::<HashSet<_>>();
        let mut effect_instances = canonical_effects.instances.clone();
        effect_instances.retain(|instance| {
            let surface_id = match instance.anchor {
                oblivion_one::compositor::EffectAnchor::BeforeSurface(surface_id)
                | oblivion_one::compositor::EffectAnchor::ReplaceSurface(surface_id)
                | oblivion_one::compositor::EffectAnchor::AfterSurface(surface_id) => {
                    Some(surface_id)
                }
                oblivion_one::compositor::EffectAnchor::OutputPostProcess => None,
            };
            surface_id.is_none_or(|surface_id| !exit_surface_ids.contains(&surface_id))
        });
        effect_instances.extend(server.window_exit_effects_for_presentation(&presentation, &exits));
        effect_instances.extend(
            pending_closes
                .iter()
                .flat_map(|content| content.effect_scene.instances.iter().cloned()),
        );
        let presented_windows = match head_viewport {
            Some(viewport) => {
                effect_instances = effect_instances
                    .into_iter()
                    .filter_map(|instance| viewport.project_effect(instance, &culled_surface_ids))
                    .collect();
                viewport.project_presentation(&mut presentation);
                viewport.project_presented_windows(presented_windows)
            }
            None => presented_windows,
        };
        let mut presentation_snapshot =
            PresentationFrameSnapshot::from_sample_with_presented_windows(
                &presentation,
                presented_windows,
            );
        // The sample is stamped with the native output. A secondary head's
        // snapshot is head-local and culled, so it must carry its own output:
        // the server keeps only native presentations as the authority for
        // hit testing, window moves and animation acknowledgement.
        let presenting_output_id = server.presenting_output_id();
        if let Some(output_id) = presenting_output_id {
            presentation_snapshot.output_id = output_id;
        }
        // The shared backdrop point travels with the rebuilt scene; without it
        // shell layer blurs silently fall back to exact captures.
        let mut shared_backdrop_point = canonical_effects.shared_backdrop_point;
        remap_effect_visual_groups_to_scene(
            &mut effect_instances,
            &mut shared_backdrop_point,
            surfaces.as_ref(),
            &decorations,
            popup_surface_ids.as_ref(),
            &external_overlay_surface_ids,
        );
        let effects = ResolvedEffectScene::new(canonical_effects.generation, effect_instances)
            .with_shared_backdrop_point(shared_backdrop_point);
        // The agent's pointer goes on top, after everything that indexes the
        // surface list: it belongs to no window and takes no effects.
        let mut surfaces = surfaces;
        let mut all_canonical_ordered_nodes = all_canonical_ordered_nodes;
        let mut all_canonical_ordered_owners = all_canonical_ordered_owners;
        let mut external_overlay_surface_ids = external_overlay_surface_ids;
        if let Some((pointer, scene_node_id)) = server.agent_pointer_overlay() {
            let owner = pointer.surface_id;
            if !external_overlay_surface_ids.is_empty() {
                external_overlay_surface_ids.push(owner);
            }
            surfaces.to_mut().extend(
                translate_frame_surfaces(Cow::Owned(vec![pointer]), head_translation)
                    .into_owned(),
            );
            all_canonical_ordered_nodes.to_mut().push(scene_node_id);
            all_canonical_ordered_owners.to_mut().push(owner);
        }
        let mut snapshot =
            NativeSceneSnapshot::from_surfaces_with_scene_nodes_and_presentation_owners(
                surfaces.as_ref(),
                all_canonical_ordered_nodes.as_ref(),
                all_canonical_ordered_owners.as_ref(),
                decorations
                    .iter()
                    .map(DecorationRenderInstance::scene_snapshot)
                    .collect(),
                popup_surface_ids.as_ref(),
            );
        let (output_width, output_height) = head_viewport.map_or_else(
            || server.output_dimensions(),
            NativeHeadViewport::dimensions,
        );
        let physical_effect_damage = EffectRect::new(0, 0, output_width, output_height)
            .map(|output_bounds| {
                freeze_native_effect_damage(&effects, &effect_registry_generation, output_bounds)
            })
            .unwrap_or_else(|| {
                NativeEffectDamageFrameSnapshot::conservative_full(
                    effect_registry_generation.generation,
                    effects.frame_demand_snapshot().dirty_region,
                )
            });
        snapshot.physical_effect_damage = physical_effect_damage;
        if let Some(output_bounds) = EffectRect::new(0, 0, output_width, output_height) {
            snapshot.presentation_effect_influences = freeze_presentation_effect_influences(
                &effects,
                &effect_registry_generation,
                output_bounds,
                |surface_id| {
                    if let Some(exit) = exits.iter().find(|exit| {
                        exit.content
                            .surfaces
                            .iter()
                            .any(|surface| surface.surface_id == surface_id)
                    }) {
                        return Some((exit.content.scene_node_id, exit.content.root_surface_id));
                    }
                    let root_surface_id = server.presentation_owner_root_for_surface(surface_id);
                    server
                        .presentation_scene_node_id_for_root(root_surface_id)
                        .map(|scene_node_id| (scene_node_id, root_surface_id))
                },
            );
        }
        let mut window_corners = server.window_corner_masks(surfaces.as_ref());
        window_corners.retain(|mask| {
            !pending_closes
                .iter()
                .any(|content| content.root_surface_id == mask.root_surface_id)
        });
        window_corners.extend(
            pending_closes
                .iter()
                .filter_map(|content| content.frozen_corner_mask),
        );
        window_corners.sort_by_key(|mask| mask.root_surface_id);
        let window_shadow_style = oblivion_one::window_shadows::window_shadow_style();
        snapshot.shadows = snapshot.shadow_footprints(&window_corners, window_shadow_style);
        // Windows inside a minimize/restore Genie keep their rounded frame:
        // the lamp masks its mesh with the same corner mask (no shadow).
        for mask in server.window_corner_masks(&lifecycle_surfaces) {
            if !window_corners
                .iter()
                .any(|existing| existing.root_surface_id == mask.root_surface_id)
            {
                window_corners.push(mask);
            }
        }
        window_corners.sort_by_key(|mask| mask.root_surface_id);
        static BACKGROUND_OCCLUSION: OnceLock<bool> = OnceLock::new();
        let occlusion_enabled = *BACKGROUND_OCCLUSION.get_or_init(|| {
            std::env::var_os("TYPHON_BACKGROUND_OCCLUSION_DAMAGE").is_none_or(|v| v == "1")
        });
        let occlusion_blockers = u64::from(!occlusion_enabled)
            | (u64::from(overview) << 1)
            | (u64::from(special_workspace_dim.is_active()) << 2)
            | (u64::from(workspace_presentation_sample.is_some()) << 3)
            | (u64::from(special_workspace_presentation.is_some()) << 4)
            | (u64::from(wallpaper_echo.is_some()) << 5)
            | (u64::from(
                !lifecycle.samples.is_empty() || !exits.is_empty() || !pending_closes.is_empty(),
            ) << 6)
            | (u64::from(!external_overlay_surface_ids.is_empty()) << 7)
            | (u64::from(
                effects
                    .instances
                    .iter()
                    .any(|effect| effect.stable_backdrop_signature.is_some()),
            ) << 8)
            | (u64::from(
                !presentation_snapshot.transforms.is_empty()
                    || !presentation_snapshot.clips.is_empty(),
            ) << 9)
            | snapshot.occlusion_input_blockers(surfaces.as_ref());
        if occlusion_blockers == 0 {
            // A translucent window cannot prove opacity, but unrelated
            // fully opaque windows can still hide background pixels.
            let translucent_owners: smallvec::SmallVec<[u32; 8]> = presentation_snapshot
                .opacities
                .iter()
                .filter(|o| !o.opacity.is_opaque())
                .map(|o| o.root_surface_id)
                .collect();
            let exact_backdrop_ids: smallvec::SmallVec<[_; 8]> = effects
                .instances
                .iter()
                .filter(|effect| {
                    effect.backdrop_reuse == oblivion_one::compositor::EffectBackdropReuse::Exact
                })
                .map(|effect| effect.id)
                .collect();
            snapshot.freeze_background_occlusion(
                surfaces.as_ref(),
                &window_corners,
                &translucent_owners,
                &exact_backdrop_ids,
                output_width,
                output_height,
            );
        }
        super::resource_efficiency::note_frame_occlusion_native(
            occlusion_blockers,
            snapshot.occluded_surface_ids.len() as u64,
        );
        let (snapshot, mut scene_identity_signature) = finalize_snapshot(
            snapshot,
            &external_overlay_surface_ids,
            special_workspace_dim,
            visibility,
            &effects,
        );
        if let Some(workspace_sample) = &workspace_presentation_sample {
            scene_identity_signature = scene_identity_signature.wrapping_mul(0x0000_0100_0000_01b3)
                ^ workspace_sample.signature;
        }
        if let Some(special_sample) = &special_workspace_presentation {
            scene_identity_signature = scene_identity_signature.wrapping_mul(0x0000_0100_0000_01b3)
                ^ special_sample.signature;
        }
        if let Some(echo) = &wallpaper_echo {
            scene_identity_signature = echo.fold_signature(scene_identity_signature);
        }
        #[cfg(test)]
        {
            note_snapshot_finalization();
            note_identity_computation();
        }
        if let Some(viewport) = head_viewport.filter(|viewport| viewport.is_translated()) {
            super::head_viewport::log_head_scene(
                viewport,
                surfaces.as_ref(),
                culled_surface_ids.len(),
                decorations.len(),
                effects.instances.len(),
                effect_scene_visible_instances,
            );
        }
        let canonical_presented_surfaces = canonical_frame_surfaces
            .iter()
            .filter(|surface| canonical_surface_ids.contains(&surface.surface_id))
            .cloned()
            .collect::<Vec<_>>();
        let canonical_presented_nodes = all_canonical_ordered_surfaces
            .iter()
            .zip(all_canonical_ordered_nodes.iter().copied())
            .filter_map(|(surface, node)| {
                canonical_surface_ids
                    .contains(&surface.surface_id)
                    .then_some(node)
            })
            .collect::<Vec<_>>();
        let canonical_presented_owners = all_canonical_ordered_surfaces
            .iter()
            .zip(all_canonical_ordered_owners.iter().copied())
            .filter_map(|(surface, owner)| {
                canonical_surface_ids
                    .contains(&surface.surface_id)
                    .then_some(owner)
            })
            .collect::<Vec<_>>();
        let canonical_presented_keys = canonical_presented_surfaces
            .iter()
            .map(|surface| {
                canonical_key_by_surface
                    .get(&surface.surface_id)
                    .copied()
                    .flatten()
            })
            .collect::<Vec<_>>();
        let mut canonical_snapshot = snapshot.clone();
        canonical_snapshot
            .surfaces
            .retain(|surface| canonical_surface_ids.contains(&surface.surface_id));
        let canonical_visual_root_surface_ids = canonical_snapshot
            .surfaces
            .iter()
            .map(|surface| surface.visual_root_surface_id)
            .collect::<Vec<_>>();
        let canonical_scene_evidence = presenting_output_id.and_then(|output_id| {
            let captured = PresentedCanonicalSceneSnapshot::try_capture(
                output_id,
                render_generation,
                canonical_effects.signature,
                &canonical_presented_surfaces,
                &canonical_presented_nodes,
                &canonical_presented_owners,
                &canonical_presented_keys,
                &canonical_visual_root_surface_ids,
            );
            log_canonical_scene_capture(captured.as_ref().err());
            captured.ok().map(|mut evidence| {
                // The ordinary scene proof protects backdrop sampling, but
                // effect-owning families may themselves contribute pixels.
                // Keep every such family live and let unknown consumers fail
                // closed via freeze_background_occlusion's existing guards.
                let mut covered = snapshot.occluded_surface_ids.clone();
                if !effects.instances.is_empty() && !covered.is_empty() {
                    covered = covered
                        .iter()
                        .copied()
                        .filter(|id| {
                            let Some(surface) =
                                snapshot.surfaces.iter().find(|s| s.surface_id == *id)
                            else {
                                return false;
                            };
                            !snapshot
                                .physical_effect_damage
                                .instances
                                .iter()
                                .any(|effect| {
                                    effect.backdrop_anchor.is_none_or(|(anchor, _)| {
                                        snapshot
                                            .surfaces
                                            .iter()
                                            .find(|s| s.surface_id == anchor)
                                            .is_none_or(|anchor_surface| {
                                                anchor_surface.presentation_owner_root_surface_id
                                                    == surface.presentation_owner_root_surface_id
                                            })
                                    })
                                })
                        })
                        .collect();
                }
                evidence.visibility_epoch = server.frame_visibility_epoch();
                evidence.fully_occluded_surface_ids = covered;
                evidence
            })
        });
        let (lifecycle_surfaces, lifecycle_decorations) = if head_translation == (0, 0) {
            (lifecycle_surfaces, lifecycle_decorations)
        } else {
            let (dx, dy) = head_translation;
            (
                translate_frame_surfaces(Cow::Owned(lifecycle_surfaces), head_translation)
                    .into_owned(),
                lifecycle_decorations
                    .iter()
                    .map(|decoration| {
                        decoration.translated_by_logical_offset(f64::from(dx), f64::from(dy))
                    })
                    .collect(),
            )
        };
        let resize_morphs = server.resize_morph_samples(&presentation);
        let window_exit_evidence = exits
            .iter()
            .map(|exit| WindowExitFrameEvidence {
                identity: exit.identity,
                payload_id: exit.payload_id,
                root_surface_id: exit.content.root_surface_id,
                scene_node_id: exit.content.scene_node_id,
            })
            .collect();
        Self {
            surfaces,
            surface_scene_node_ids: all_canonical_ordered_nodes,
            presentation_owner_root_surface_ids: all_canonical_ordered_owners,
            decorations,
            window_corners,
            window_shadow_style,
            popup_surface_ids,
            external_overlay_surface_ids,
            special_workspace_dim,
            wallpaper_echo,
            resize_morphs,
            render_generation,
            visibility,
            snapshot,
            canonical_scene_evidence,
            scene_identity_signature,
            workspace_presentation_sample,
            special_workspace_presentation,
            effects,
            effect_scene_resolution_ns,
            effect_scene_visible_instances,
            presentation,
            presentation_snapshot,
            lifecycle,
            lifecycle_marker_insertions,
            lifecycle_surfaces,
            lifecycle_decorations,
            lifecycle_snapshot,
            window_exit_evidence,
            window_preview: None,
        }
    }
    pub(crate) fn into_owned(self) -> ResolvedNativeFrameScene<'static> {
        ResolvedNativeFrameScene {
            window_preview: self.window_preview,
            surfaces: Cow::Owned(self.surfaces.into_owned()),
            surface_scene_node_ids: Cow::Owned(self.surface_scene_node_ids.into_owned()),
            presentation_owner_root_surface_ids: Cow::Owned(
                self.presentation_owner_root_surface_ids.into_owned(),
            ),
            decorations: self.decorations,
            window_corners: self.window_corners,
            window_shadow_style: self.window_shadow_style,
            popup_surface_ids: Cow::Owned(self.popup_surface_ids.into_owned()),
            external_overlay_surface_ids: self.external_overlay_surface_ids,
            special_workspace_dim: self.special_workspace_dim,
            wallpaper_echo: self.wallpaper_echo,
            resize_morphs: self.resize_morphs,
            render_generation: self.render_generation,
            visibility: self.visibility,
            snapshot: self.snapshot,
            canonical_scene_evidence: self.canonical_scene_evidence,
            scene_identity_signature: self.scene_identity_signature,
            workspace_presentation_sample: self.workspace_presentation_sample,
            special_workspace_presentation: self.special_workspace_presentation,
            effects: self.effects,
            effect_scene_resolution_ns: self.effect_scene_resolution_ns,
            effect_scene_visible_instances: self.effect_scene_visible_instances,
            presentation: self.presentation,
            presentation_snapshot: self.presentation_snapshot,
            lifecycle: self.lifecycle,
            lifecycle_marker_insertions: self.lifecycle_marker_insertions,
            lifecycle_surfaces: self.lifecycle_surfaces,
            lifecycle_decorations: self.lifecycle_decorations,
            lifecycle_snapshot: self.lifecycle_snapshot,
            window_exit_evidence: self.window_exit_evidence,
        }
    }

    pub(crate) fn surface_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.surfaces.iter().map(|surface| surface.surface_id)
    }

    pub(crate) fn decoration_identities(&self) -> impl Iterator<Item = (WindowId, u32)> + '_ {
        self.decorations
            .iter()
            .map(DecorationRenderInstance::scene_snapshot)
            .map(|snapshot| snapshot.identity())
    }

    pub(crate) fn snapshot_ref(&self) -> &NativeSceneSnapshot {
        self.debug_assert_snapshot_consistency();
        &self.snapshot
    }

    pub(crate) fn snapshot_owned(&self) -> NativeSceneSnapshot {
        self.debug_assert_snapshot_consistency();
        #[cfg(test)]
        note_snapshot_owned_clone();
        self.snapshot.clone()
    }

    fn debug_assert_snapshot_consistency(&self) {
        assert_surface_scene_node_alignment(
            self.surfaces.as_ref(),
            self.surface_scene_node_ids.as_ref(),
        );
        debug_assert!(
            self.surface_scene_node_ids.iter().copied().eq(self
                .snapshot
                .surfaces
                .iter()
                .map(|surface| surface.scene_node_id)),
            "resolved frame scene and its snapshot diverged on SceneNode identity"
        );
        debug_assert!(
            self.surface_ids().eq(self
                .snapshot
                .surfaces
                .iter()
                .map(|surface| surface.surface_id)),
            "resolved frame scene and its snapshot diverged on surfaces"
        );
        debug_assert!(
            self.decoration_identities().eq(self
                .snapshot
                .decorations
                .iter()
                .map(DecorationSceneSnapshot::identity)),
            "resolved frame scene and its snapshot diverged on decorations"
        );
    }

    pub(crate) fn scene_identity_signature(&self) -> u64 {
        self.scene_identity_signature
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeRepaintInputs {
    // Retained for cycle diagnostics only; accepting a socket is not visual work.
    pub(crate) accepted_clients: bool,
    pub(crate) render_generation_changed: bool,
    pub(crate) pending_frame_work: bool,
    pub(crate) only_pending_surface_frame_callbacks: bool,
    pub(crate) redraw_requested: bool,
    pub(crate) cursor_work_pending: bool,
    pub(crate) effect_work_pending: bool,
    pub(crate) effect_dirty_region: EffectRegion,
    pub(crate) page_flip_pending: bool,
    pub(crate) workspace_animation_work: bool,
}

#[cfg(test)]
pub(crate) fn earliest_native_deadline(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(deadline), None) | (None, Some(deadline)) => Some(deadline),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeRepaintDecision {
    pub(crate) repaint: bool,
    pub(crate) protocol_only_present: bool,
}

pub(crate) fn native_repaint_decision(inputs: NativeRepaintInputs) -> NativeRepaintDecision {
    if inputs.page_flip_pending {
        return NativeRepaintDecision {
            repaint: false,
            protocol_only_present: false,
        };
    }

    let effect_work_pending = inputs.effect_work_pending || !inputs.effect_dirty_region.is_empty();
    let protocol_only_present = inputs.pending_frame_work
        && inputs.only_pending_surface_frame_callbacks
        && !inputs.render_generation_changed
        && !inputs.redraw_requested
        && !inputs.workspace_animation_work
        && !effect_work_pending;
    NativeRepaintDecision {
        // Accepting a socket is protocol progress, not visual work.  The
        // accepted-client bit is retained in the input for diagnostics, but
        // a client must create visible scene or protocol-owned output work
        // before the primary renderer is scheduled.
        repaint: inputs.render_generation_changed
            || inputs.redraw_requested
            || inputs.cursor_work_pending
            || effect_work_pending
            || inputs.workspace_animation_work
            || (inputs.pending_frame_work && !protocol_only_present),
        protocol_only_present,
    }
}

#[allow(dead_code, reason = "Reserved for alternate runtime paths")]
pub(crate) fn normalize_refresh_hz(refresh_hz: u32) -> u32 {
    if refresh_hz == 0 {
        60
    } else {
        refresh_hz.clamp(30, 360)
    }
}

#[derive(Debug, Default)]
pub(crate) struct NativeFrameRenderer {
    pub(crate) scene_renderer: DesktopSceneRenderer,
    pub(crate) frame: Vec<u32>,
}

impl NativeFrameRenderer {
    pub(crate) fn with_cursor_image(
        cursor_image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    ) -> Self {
        Self {
            scene_renderer: DesktopSceneRenderer::with_cursor_image(cursor_image),
            frame: Vec::new(),
        }
    }

    pub(crate) fn set_cursor_image(
        &mut self,
        cursor_image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    ) {
        self.scene_renderer.set_cursor_image(cursor_image);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeCursorRenderMode {
    Software,
    SoftwareClient,
    Hardware,
}

impl NativeCursorRenderMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Software => "software",
            Self::SoftwareClient => "software_client",
            Self::Hardware => "hardware",
        }
    }

    pub(crate) const fn is_software(self) -> bool {
        matches!(self, Self::Software | Self::SoftwareClient)
    }

    /// Cursor mode for a private capture: a capture that keeps the cursor
    /// must composite it even while the output shows it on a hardware plane.
    pub(crate) const fn for_capture(self, include_cursor: bool, client_cursor: bool) -> Self {
        match self {
            Self::Hardware if include_cursor && client_cursor => Self::SoftwareClient,
            Self::Hardware if include_cursor => Self::Software,
            mode => mode,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeCursorPreference {
    Auto,
    Hardware,
    Software,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeCursorSchedulingPolicy {
    Auto,
    Piggyback,
    Software,
}

impl NativeCursorSchedulingPolicy {
    pub(crate) fn from_env() -> Self {
        match std::env::var("OBLIVION_ONE_CURSOR_SCHEDULING") {
            Ok(value) if value == "piggyback" => Self::Piggyback,
            Ok(value) if value == "software" => Self::Software,
            Ok(value) if value == "auto" => Self::Auto,
            Ok(value) => {
                eprintln!(
                    "native cursor: unknown OBLIVION_ONE_CURSOR_SCHEDULING={value:?}; using auto"
                );
                Self::Auto
            }
            Err(_) => Self::Auto,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Piggyback => "piggyback",
            Self::Software => "software",
        }
    }
}

/// Cursor output is lower-priority work than a primary scene transaction.  A
/// request opens one output opportunity for the client to respond; it does
/// not reserve the Atomic commit arbiter.  The desired epoch is replaced by
/// newer input while that opportunity is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeCursorOutputDisposition {
    PiggybackPrimary,
    DeferForPrimary,
    SubmitPlaneDelta,
    SoftwareOverlay,
    Noop,
}

/// Snapshot of primary/KMS ownership relevant to one cursor service
/// opportunity. `primary_scene_work_pending` alone is deliberately not a
/// carrier: Auto may bypass unready scene work after its service window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeCursorPrimaryState {
    pub(crate) primary_scene_work_pending: bool,
    pub(crate) ready_primary_carrier_attachable: bool,
    pub(crate) primary_target_owned: bool,
    pub(crate) primary_worker_queued: bool,
    pub(crate) primary_kernel_submitted: bool,
    pub(crate) independent_kms_admission: bool,
    pub(crate) physical_admission: NativeCursorPhysicalAdmission,
}

/// An in-progress render or a planned primary target owns the next service
/// opportunity even before its pixels reach READY. Only the separately
/// qualified earlier-READY bypass may override this ownership.
pub(crate) const fn cursor_primary_target_owned(
    ready: bool,
    rendering: bool,
    target_reserved: bool,
    qualified_ready_bypass: bool,
) -> bool {
    if ready && qualified_ready_bypass {
        return false;
    }
    ready || rendering || target_reserved
}

/// Physical KMS timing authority for a cursor submission. This is kept
/// separate from cursor freshness debt: a worker may accept a future target
/// now and sleep until its worker wake, while synchronous transport must wait
/// for the target's service admission point in the reactor.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeCursorPhysicalAdmission {
    #[default]
    NotRequired,
    /// Worker admission is legal now; the worker owns the physical wait.
    WorkerQueueNow,
    /// Synchronous transport has reached the physical service point.
    PhysicalNow,
    /// Synchronous transport must wait for this exact service point.
    PhysicalAt(u64),
    /// No current physical target can legally carry the hardware cursor.
    NoValidOpportunity,
}

impl NativeCursorPhysicalAdmission {
    const fn permits_submit_at(self, now_ns: u64) -> bool {
        match self {
            Self::NotRequired | Self::WorkerQueueNow | Self::PhysicalNow => true,
            Self::PhysicalAt(deadline_ns) => now_ns >= deadline_ns,
            Self::NoValidOpportunity => false,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeCursorOutputArbitration {
    pending_since_ns: Option<u64>,
    // Immutable freshness debt for the pending epoch, first assigned from
    // its real service opportunity. Rebinding a physical target never slides
    // this deadline.
    deadline_ns: Option<u64>,
    planning_retry_ns: Option<u64>,
    retry_not_before_ns: Option<u64>,
    // Optional bounded VRR coalescing, independent of physical KMS authority.
    vrr_piggyback_until_ns: Option<u64>,
    service_opportunity: Option<CursorServiceOpportunity>,
    desired_epoch: u64,
    primary_response_window_open: bool,
    hardware_cursor_pending: bool,
    software_overlay_pending: bool,
    pub(crate) response_windows_opened: u64,
    pub(crate) changes_coalesced: u64,
    pub(crate) plane_delta_plans: u64,
    pub(crate) plane_delta_submissions: u64,
    pub(crate) plane_delta_deferred_for_primary: u64,
    pub(crate) cursor_state_piggybacked: u64,
    pub(crate) idle_hardware_updates: u64,
    pub(crate) idle_software_updates: u64,
    pub(crate) ready_primary_piggybacks: u64,
    pub(crate) unready_primary_bypass_decisions: u64,
    pub(crate) kms_busy_retries: u64,
    pub(crate) cursor_service_target_misses: u64,
}

impl NativeCursorOutputArbitration {
    #[cfg(test)]
    pub(crate) fn request(&mut self, epoch: u64, now_ns: u64, deadline_ns: u64) {
        self.request_with_source(epoch, now_ns, Some(deadline_ns), None, false);
    }

    pub(crate) fn request_hardware(&mut self, epoch: u64, now_ns: u64, deadline_ns: u64) {
        self.request_with_source(epoch, now_ns, Some(deadline_ns), None, true);
    }

    pub(crate) fn request_hardware_for_planning_retry(
        &mut self,
        epoch: u64,
        now_ns: u64,
        retry_at_ns: u64,
    ) {
        self.request_with_source(epoch, now_ns, None, None, true);
        self.service_opportunity = None;
        self.planning_retry_ns = Some(retry_at_ns.max(now_ns.saturating_add(1)));
    }

    pub(crate) fn request_hardware_for_opportunity(
        &mut self,
        epoch: u64,
        now_ns: u64,
        opportunity: CursorServiceOpportunity,
    ) {
        self.request_with_source(
            epoch,
            now_ns,
            Some(opportunity.service_deadline_ns),
            Some(opportunity),
            true,
        );
    }

    /// Refresh physical KMS ownership for the same pending cursor work.
    /// `service_deadline_ns` admits work at its deadline; only physical
    /// target expiry, output-generation change, or primary ordering can
    /// invalidate the current opportunity.
    pub(crate) fn reconcile_pending_service_opportunity(
        &mut self,
        opportunity: CursorServiceOpportunity,
        now_ns: u64,
    ) {
        debug_assert!(self.pending_since_ns.is_some());
        self.planning_retry_ns = None;
        if self.deadline_ns.is_none() {
            self.deadline_ns = Some(opportunity.service_deadline_ns);
        }

        let replace_opportunity = self.service_opportunity.is_none_or(|current| {
            let current_claim = current.target.physical_claim();
            let new_claim = opportunity.target.physical_claim();
            let output_generation_changed =
                current_claim.clock_generation != new_claim.clock_generation;
            let new_reservation_invalidates_current =
                opportunity.ordering_after_primary.is_some_and(|primary| {
                    let primary_claim = primary.physical_claim();
                    current_claim.clock_generation == primary_claim.clock_generation
                        && current_claim.sequence <= primary_claim.sequence
                });
            let current_physical_target_expired = current.target.presentation_time.get() <= now_ns
                || current.submit_window.commit_complete_deadline_ns() <= now_ns;

            output_generation_changed
                || new_reservation_invalidates_current
                || (current.target.identity() != opportunity.target.identity()
                    && current_physical_target_expired)
        });

        if replace_opportunity {
            // Do not transfer speculative hold time to a new physical claim.
            if self.vrr_piggyback_until_ns.is_some() {
                self.vrr_piggyback_until_ns = Some(now_ns);
            }
            self.service_opportunity = Some(opportunity);
            if self.deadline_ns.is_some_and(|deadline| deadline <= now_ns) {
                self.cursor_service_target_misses =
                    self.cursor_service_target_misses.saturating_add(1);
            }
        }
    }

    pub(super) fn repair_protected_cursor_opportunity(
        &mut self, opportunity: CursorServiceOpportunity, now_ns: u64,
        protected: crate::native_output::kms_worker::ProtectedFixedClaim,
    ) -> bool {
        use crate::native_output::kms_worker::{fixed_admission_fits, fixed_offer_can_admit_before};
        let Some(current) = self.service_opportunity else { return false; };
        let old = current.target.physical_claim();
        let new = opportunity.target.physical_claim();
        if !self.can_use_early_fixed_bypass(now_ns)
            || opportunity.ordering_after_primary.is_some() || current.ordering_after_primary.is_some()
            || current.submit_window.mode_key() != opportunity.submit_window.mode_key()
            || old.clock_generation != new.clock_generation
            || !fixed_offer_can_admit_before(opportunity.target, opportunity.submit_window, now_ns, [protected])
        { return false; }
        let same_claim = old == new;
        let strictly_later = new.sequence > old.sequence && new.presentation_time > old.presentation_time;
        if !(same_claim && opportunity.dispatch_budget_ns > current.dispatch_budget_ns
            || strictly_later && !fixed_admission_fits(current.target, current.submit_window,
                now_ns, opportunity.dispatch_budget_ns))
        { return false; }
        self.deadline_ns = Some(self.deadline_ns.map_or(opportunity.service_deadline_ns, |old|
            old.min(opportunity.service_deadline_ns)));
        self.service_opportunity = Some(opportunity);
        self.planning_retry_ns = None;
        self.vrr_piggyback_until_ns = None;
        true
    }

    /// Only the READY-primary reordering policy may pull an already planned
    /// cursor opportunity earlier. Keep the input age and retry backoff;
    /// never postpone the original freshness deadline.
    pub(crate) fn pull_in_independent_cursor_opportunity(
        &mut self,
        opportunity: CursorServiceOpportunity,
        now_ns: u64,
    ) -> bool {
        let Some(current) = self.service_opportunity else { return false; };
        let old = current.target.physical_claim();
        let new = opportunity.target.physical_claim();
        if !self.pending()
            || !self.hardware_cursor_pending
            || opportunity.ordering_after_primary.is_some()
            || current.submit_window.mode_key() != opportunity.submit_window.mode_key()
            || old.clock_generation != new.clock_generation
            || new.sequence >= old.sequence
            || new.presentation_time >= old.presentation_time
            || opportunity.submit_window.target_presentation_ns() != new.presentation_time.get()
            || now_ns > opportunity.submit_window.worker_wake_at_ns()
        {
            return false;
        }
        self.deadline_ns = Some(self.deadline_ns.map_or(opportunity.service_deadline_ns, |old|
            old.min(opportunity.service_deadline_ns)));
        self.service_opportunity = Some(opportunity);
        self.planning_retry_ns = None;
        self.vrr_piggyback_until_ns = None;
        true
    }

    fn request_with_source(
        &mut self,
        epoch: u64,
        now_ns: u64,
        deadline_ns: Option<u64>,
        opportunity: Option<CursorServiceOpportunity>,
        hardware_cursor: bool,
    ) {
        if self.pending_since_ns.is_none() {
            self.pending_since_ns = Some(now_ns);
            self.deadline_ns = opportunity
                .map(|opportunity| opportunity.service_deadline_ns)
                .or(deadline_ns);
            self.planning_retry_ns = None;
            self.retry_not_before_ns = None;
            self.service_opportunity = opportunity;
            self.primary_response_window_open = true;
            self.response_windows_opened = self.response_windows_opened.saturating_add(1);
        } else {
            if epoch != self.desired_epoch {
                self.changes_coalesced = self.changes_coalesced.saturating_add(1);
            }
            if let Some(opportunity) = opportunity {
                self.reconcile_pending_service_opportunity(opportunity, now_ns);
            }
        }
        self.desired_epoch = epoch;
        self.hardware_cursor_pending |= hardware_cursor;
    }

    pub(crate) const fn deadline_ns(&self) -> Option<u64> {
        self.deadline_ns
    }

    pub(crate) const fn service_opportunity(&self) -> Option<CursorServiceOpportunity> {
        self.service_opportunity
    }

    pub(crate) fn physical_admission_for_transport(
        &self,
        transport: KmsCommitWorkerTransport,
        now_ns: u64,
    ) -> NativeCursorPhysicalAdmission {
        if !self.pending() {
            return NativeCursorPhysicalAdmission::NotRequired;
        }
        if !self.hardware_cursor_pending {
            return NativeCursorPhysicalAdmission::NoValidOpportunity;
        }
        let Some(opportunity) = self.service_opportunity else {
            return NativeCursorPhysicalAdmission::NoValidOpportunity;
        };
        let target_expired = opportunity.target.presentation_time.get() <= now_ns
            || (transport == KmsCommitWorkerTransport::Synchronous
                && opportunity.submit_window.commit_complete_deadline_ns() <= now_ns);
        if target_expired {
            return NativeCursorPhysicalAdmission::NoValidOpportunity;
        }
        if transport == KmsCommitWorkerTransport::Worker {
            return NativeCursorPhysicalAdmission::WorkerQueueNow;
        }
        if opportunity.service_deadline_ns > now_ns {
            NativeCursorPhysicalAdmission::PhysicalAt(opportunity.service_deadline_ns)
        } else {
            NativeCursorPhysicalAdmission::PhysicalNow
        }
    }

    /// Return the physical-admission wake only after freshness is already
    /// mature. Worker transport has a separate timed queue and never uses
    /// this reactor deadline.
    pub(crate) fn synchronous_physical_admission_wake_deadline_ns(
        &self,
        now_ns: u64,
    ) -> Option<u64> {
        if !self.pending()
            || !self.hardware_cursor_pending
            || self.planning_retry_ns.is_some()
            || !self.due(now_ns)
        {
            return None;
        }
        let deadline_ns = self.service_opportunity?.service_deadline_ns;
        (deadline_ns > now_ns).then_some(deadline_ns)
    }

    /// Return the cursor response deadline only while it is still a future
    /// temporal boundary.  Matured debt remains pending for disposition and
    /// exact epoch settlement, but its old timestamp must not poll the owner
    /// that now controls progress.
    pub(crate) fn wake_deadline_ns(&self, now_ns: u64) -> Option<u64> {
        if self.planning_retry_ns.is_some() {
            return None;
        }
        let deadline_ns = self
            .deadline_ns
            .into_iter()
            .chain(self.retry_not_before_ns)
            .chain(self.vrr_piggyback_until_ns)
            .max()?;
        (deadline_ns > now_ns).then_some(deadline_ns)
    }

    pub(crate) fn planning_retry_wake_deadline_ns(&self, now_ns: u64) -> Option<u64> {
        self.planning_retry_ns
            .filter(|deadline_ns| *deadline_ns > now_ns)
    }

    pub(crate) fn has_future_wake_requirement(
        &self,
        now_ns: u64,
        transport: KmsCommitWorkerTransport,
    ) -> bool {
        self.wake_deadline_ns(now_ns).is_some()
            || self.planning_retry_wake_deadline_ns(now_ns).is_some()
            || (transport == KmsCommitWorkerTransport::Synchronous
                && self
                    .synchronous_physical_admission_wake_deadline_ns(now_ns)
                    .is_some())
    }

    /// Delay an independent plane delta only when a primary is imminent.
    /// The original freshness deadline never slides with subsequent motion.
    pub(crate) fn update_vrr_piggyback_hold(
        &mut self,
        now_ns: u64,
        eligible: bool,
        expected_owner_ns: Option<u64>,
        primary_work_pending: bool,
    ) {
        const MAX_EXTRA_NS: u64 = 2_000_000;
        const MAX_AGE_NS: u64 = 8_000_000;
        const OWNER_SLACK_NS: u64 = 500_000;
        if !eligible
            || !self.hardware_cursor_pending
            || self.software_overlay_pending
            || self.planning_retry_ns.is_some()
            || self.service_opportunity.is_none()
        {
            self.vrr_piggyback_until_ns = None;
            return;
        }
        let (Some(since), Some(deadline)) = (self.pending_since_ns, self.deadline_ns) else {
            self.vrr_piggyback_until_ns = None;
            return;
        };
        let Some(opportunity) = self.service_opportunity else {
            return;
        };
        // Preserve dispatch budget and a small reactor admission margin.
        // A speculative hold must never intentionally miss this KMS window.
        let physical_cap = opportunity
            .submit_window
            .commit_complete_deadline_ns()
            .saturating_sub(opportunity.dispatch_budget_ns)
            .saturating_sub(100_000);
        let cap = deadline
            .saturating_add(MAX_EXTRA_NS)
            .min(since.saturating_add(MAX_AGE_NS))
            .min(physical_cap);
        if now_ns >= cap {
            self.vrr_piggyback_until_ns = None;
            return;
        }
        // Once armed, preserve the bound when the expected primary arrives.
        // No new hold is opened for a newer coalesced cursor epoch.
        if let Some(until) = self.vrr_piggyback_until_ns {
            self.vrr_piggyback_until_ns = Some(until.min(cap));
            if now_ns < until && !primary_work_pending && expected_owner_ns.is_none() {
                // Prediction was invalidated. Release immediately, and do not
                // start a second hold for this pending response window.
                self.vrr_piggyback_until_ns = Some(now_ns);
            }
            return;
        }
        self.vrr_piggyback_until_ns = expected_owner_ns
            .filter(|expected| *expected >= now_ns && *expected <= cap)
            .map(|expected| expected.saturating_add(OWNER_SLACK_NS).min(cap))
            .filter(|until| *until > deadline && *until > now_ns);
    }

    fn vrr_piggyback_held(&self, now_ns: u64) -> bool {
        self.vrr_piggyback_until_ns
            .is_some_and(|until| now_ns < until)
    }

    pub(crate) const fn desired_epoch(&self) -> u64 {
        self.desired_epoch
    }

    pub(crate) const fn pending_since_ns(&self) -> Option<u64> {
        self.pending_since_ns
    }

    pub(crate) const fn retry_not_before_ns(&self) -> Option<u64> {
        self.retry_not_before_ns
    }

    pub(crate) const fn planning_retry_ns(&self) -> Option<u64> {
        self.planning_retry_ns
    }

    pub(crate) fn pending_age_ns(&self, now_ns: u64) -> Option<u64> {
        self.pending_since_ns
            .map(|pending_since_ns| now_ns.saturating_sub(pending_since_ns))
    }

    pub(crate) const fn pending(&self) -> bool {
        self.pending_since_ns.is_some()
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(crate) const fn hardware_cursor_pending(&self) -> bool {
        self.hardware_cursor_pending
    }

    /// A maintenance commit may only precede a known future hardware
    /// cursor opportunity. Unknown/retrying or software work blocks it.
    pub(crate) fn independent_maintenance_protection(&self) -> Option<(CursorServiceOpportunity, u64)> {
        if !self.pending() || !self.hardware_cursor_pending || self.software_overlay_pending
            || self.planning_retry_ns.is_some() || self.retry_not_before_ns.is_some()
            || self.vrr_piggyback_until_ns.is_some()
        { return None; }
        Some((self.service_opportunity?, self.deadline_ns?))
    }

    pub(crate) fn can_use_early_fixed_bypass(&self, now_ns: u64) -> bool {
        self.pending() && self.hardware_cursor_pending && !self.software_overlay_pending
            && self.service_opportunity.is_some()
            && self.planning_retry_ns.is_none()
            && self.retry_not_before_ns.is_none_or(|retry| now_ns >= retry)
            && !self.vrr_piggyback_held(now_ns)
    }

    pub(crate) fn due(&self, now_ns: u64) -> bool {
        if let Some(planning_retry_ns) = self.planning_retry_ns {
            return now_ns >= planning_retry_ns;
        }
        // Once the original freshness deadline matures, a future replacement
        // KMS target cannot reopen the primary response window. Backpressure
        // remains an independent gate.
        self.deadline_ns.is_some_and(|deadline| now_ns >= deadline)
            && self.retry_not_before_ns.is_none_or(|retry| now_ns >= retry)
            && !self.vrr_piggyback_held(now_ns)
    }

    pub(crate) fn set_software_overlay_pending(&mut self, pending: bool) {
        self.software_overlay_pending = pending;
        if pending {
            self.vrr_piggyback_until_ns = None;
        }
    }

    pub(crate) fn reconcile_hardware_cursor_liveness(&mut self, needed: bool) {
        if needed {
            self.hardware_cursor_pending = true;
        } else if self.hardware_cursor_pending {
            self.hardware_cursor_pending = false;
            self.vrr_piggyback_until_ns = None;
            if !self.software_overlay_pending {
                self.clear_pending();
            }
        }
    }

    pub(crate) fn note_disposition(&mut self, disposition: NativeCursorOutputDisposition) {
        match disposition {
            NativeCursorOutputDisposition::PiggybackPrimary => {
                self.cursor_state_piggybacked = self.cursor_state_piggybacked.saturating_add(1);
            }
            NativeCursorOutputDisposition::DeferForPrimary => {
                self.plane_delta_deferred_for_primary =
                    self.plane_delta_deferred_for_primary.saturating_add(1);
            }
            NativeCursorOutputDisposition::SubmitPlaneDelta => {
                self.plane_delta_plans = self.plane_delta_plans.saturating_add(1);
                self.idle_hardware_updates = self.idle_hardware_updates.saturating_add(1);
            }
            NativeCursorOutputDisposition::SoftwareOverlay => {
                self.idle_software_updates = self.idle_software_updates.saturating_add(1);
            }
            NativeCursorOutputDisposition::Noop => {}
        }
    }

    pub(crate) fn note_policy_disposition(
        &mut self,
        policy: NativeCursorSchedulingPolicy,
        primary: NativeCursorPrimaryState,
        disposition: NativeCursorOutputDisposition,
    ) {
        self.note_disposition(disposition);
        match (policy, disposition) {
            (
                NativeCursorSchedulingPolicy::Auto,
                NativeCursorOutputDisposition::PiggybackPrimary,
            ) if primary.ready_primary_carrier_attachable => {
                self.ready_primary_piggybacks = self.ready_primary_piggybacks.saturating_add(1);
            }
            (
                NativeCursorSchedulingPolicy::Auto,
                NativeCursorOutputDisposition::SubmitPlaneDelta,
            ) if primary.primary_scene_work_pending => {
                self.unready_primary_bypass_decisions =
                    self.unready_primary_bypass_decisions.saturating_add(1);
            }
            _ => {}
        }
    }

    pub(crate) fn note_kms_busy_retry(&mut self) {
        if self.pending() {
            self.kms_busy_retries = self.kms_busy_retries.saturating_add(1);
        }
    }

    pub(crate) fn note_plane_delta_submission(&mut self) {
        self.plane_delta_submissions = self.plane_delta_submissions.saturating_add(1);
    }

    pub(crate) const fn response_windows_opened(&self) -> u64 {
        self.response_windows_opened
    }

    pub(crate) const fn changes_coalesced(&self) -> u64 {
        self.changes_coalesced
    }

    pub(crate) const fn plane_delta_plans(&self) -> u64 {
        self.plane_delta_plans
    }

    pub(crate) const fn plane_delta_submissions(&self) -> u64 {
        self.plane_delta_submissions
    }

    pub(crate) const fn plane_delta_deferred_for_primary(&self) -> u64 {
        self.plane_delta_deferred_for_primary
    }

    pub(crate) const fn cursor_state_piggybacked(&self) -> u64 {
        self.cursor_state_piggybacked
    }

    pub(crate) const fn idle_hardware_updates(&self) -> u64 {
        self.idle_hardware_updates
    }

    pub(crate) const fn idle_software_updates(&self) -> u64 {
        self.idle_software_updates
    }

    #[cfg(test)]
    pub(crate) fn disposition(
        &self,
        now_ns: u64,
        primary_work_pending: bool,
        hardware_usable: bool,
    ) -> NativeCursorOutputDisposition {
        if !self.pending() {
            return NativeCursorOutputDisposition::Noop;
        }
        if primary_work_pending {
            return NativeCursorOutputDisposition::PiggybackPrimary;
        }
        if !self.due(now_ns) {
            return if self.primary_response_window_open {
                NativeCursorOutputDisposition::DeferForPrimary
            } else {
                NativeCursorOutputDisposition::Noop
            };
        }
        if hardware_usable && !self.software_overlay_pending {
            NativeCursorOutputDisposition::SubmitPlaneDelta
        } else {
            NativeCursorOutputDisposition::SoftwareOverlay
        }
    }

    pub(crate) fn consume(&mut self, epoch: u64) {
        if self.pending() && epoch == self.desired_epoch {
            self.clear_pending();
        }
    }

    pub(crate) fn consume_submitted_epoch(
        &mut self,
        submitted_epoch: u64,
        now_ns: u64,
        next_deadline_ns: u64,
    ) {
        if !self.pending() {
            return;
        }
        if submitted_epoch == self.desired_epoch {
            self.clear_pending();
            return;
        }
        // A newer epoch arrived while the transaction was owned. Preserve
        // its original freshness debt; the next runtime planning pass fills
        // in a new physical KMS target without moving this deadline.
        self.service_opportunity = None;
        self.retry_not_before_ns = None;
        self.vrr_piggyback_until_ns = None;
        self.planning_retry_ns = Some(next_deadline_ns.max(now_ns.saturating_add(1)));
    }

    pub(crate) fn set_retry_not_before(&mut self, retry_not_before_ns: u64) {
        if self.pending() {
            self.retry_not_before_ns = Some(retry_not_before_ns);
        }
    }

    pub(crate) fn clear_pending(&mut self) {
        self.pending_since_ns = None;
        self.deadline_ns = None;
        self.planning_retry_ns = None;
        self.retry_not_before_ns = None;
        self.vrr_piggyback_until_ns = None;
        self.service_opportunity = None;
        self.desired_epoch = 0;
        self.primary_response_window_open = false;
        self.hardware_cursor_pending = false;
        self.software_overlay_pending = false;
    }
}

pub(crate) fn update_cursor_output_arbitration(
    arbitration: &mut NativeCursorOutputArbitration,
    policy: NativeCursorSchedulingPolicy,
    cursor_epoch: u64,
    last_submitted_cursor_epoch: u64,
    now_ns: u64,
    frame_scheduler: &NativeFrameScheduler,
    software_overlay_pending: bool,
    hardware_cursor_work_pending: bool,
    service_opportunity: Option<CursorServiceOpportunity>,
) -> (bool, bool, bool) {
    arbitration.set_software_overlay_pending(software_overlay_pending);
    let hardware_cursor_unsatisfied =
        hardware_cursor_work_pending && cursor_epoch != last_submitted_cursor_epoch;
    let output_cursor_work_changed = hardware_cursor_unsatisfied || software_overlay_pending;
    let planning_retry_due = policy == NativeCursorSchedulingPolicy::Auto
        && arbitration
            .planning_retry_ns()
            .is_some_and(|deadline_ns| now_ns >= deadline_ns);
    if output_cursor_work_changed || planning_retry_due {
        if policy == NativeCursorSchedulingPolicy::Auto
            && (hardware_cursor_unsatisfied || planning_retry_due)
        {
            match service_opportunity {
                Some(opportunity)
                    if arbitration.pending() && arbitration.desired_epoch() == cursor_epoch =>
                {
                    // Runtime planning sees the same unsatisfied epoch on
                    // every pass. Reconcile its physical claim without
                    // treating it as new cursor work.
                    arbitration.reconcile_pending_service_opportunity(opportunity, now_ns);
                }
                Some(opportunity) => {
                    arbitration.request_hardware_for_opportunity(cursor_epoch, now_ns, opportunity);
                }
                None => {
                    arbitration.request_hardware_for_planning_retry(
                        cursor_epoch,
                        now_ns,
                        frame_scheduler.next_refresh_deadline_ns(now_ns),
                    );
                }
            }
        } else {
            let deadline_ns = service_opportunity.map_or_else(
                || match policy {
                    NativeCursorSchedulingPolicy::Auto => None,
                    NativeCursorSchedulingPolicy::Piggyback
                    | NativeCursorSchedulingPolicy::Software => {
                        Some(frame_scheduler.next_refresh_deadline_ns(now_ns))
                    }
                },
                |opportunity| Some(opportunity.service_deadline_ns),
            );
            arbitration.request_with_source(
                cursor_epoch,
                now_ns,
                deadline_ns,
                service_opportunity,
                hardware_cursor_unsatisfied,
            );
        }
    }
    let deadline_due = arbitration.due(now_ns);
    (
        output_cursor_work_changed,
        deadline_due,
        deadline_due && output_cursor_work_changed,
    )
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) fn plane_delta_allowed_at_deadline(
    arbitration: &mut NativeCursorOutputArbitration,
    policy: NativeCursorSchedulingPolicy,
    now_ns: u64,
    primary_work_pending: bool,
    cursor_state_changed: bool,
    hardware_usable: bool,
) -> bool {
    let disposition = cursor_output_disposition_at_deadline(
        arbitration,
        policy,
        now_ns,
        primary_work_pending,
        hardware_usable,
    );
    // Piggyback is a primary-priority policy, not a permanent prohibition on
    // idle cursor updates.  `disposition` has already selected
    // `PiggybackPrimary` whenever primary work is ready.  Once the output
    // opportunity matures with no primary work, allowing the one queued cursor
    // update prevents a permanently armed deadline in the diagnostic mode.
    cursor_state_changed && disposition == NativeCursorOutputDisposition::SubmitPlaneDelta
}

#[cfg(test)]
pub(crate) fn cursor_output_disposition_at_deadline(
    arbitration: &mut NativeCursorOutputArbitration,
    policy: NativeCursorSchedulingPolicy,
    now_ns: u64,
    primary_work_pending: bool,
    hardware_usable: bool,
) -> NativeCursorOutputDisposition {
    // This compatibility entry point models `primary_work_pending` as dirty
    // scene work. Runtime arbitration supplies the richer ownership snapshot
    // through `cursor_output_disposition_for_primary_state`.
    let primary_state = NativeCursorPrimaryState {
        primary_scene_work_pending: primary_work_pending,
        ready_primary_carrier_attachable: policy == NativeCursorSchedulingPolicy::Piggyback
            && primary_work_pending,
        independent_kms_admission: true,
        ..NativeCursorPrimaryState::default()
    };
    cursor_output_disposition_for_primary_state(
        arbitration,
        policy,
        now_ns,
        primary_state,
        hardware_usable,
    )
}

/// Decides how one pending cursor update leaves the compositor.
///
/// The branches below are evaluated top to bottom and the first match wins,
/// so their order is behavior: nothing pending, software policy, primary
/// piggyback (policy-specific, then any attachable ready carrier), planning
/// timer, VRR hold, not yet due, physical admission not yet legal, primary or
/// KMS lane ownership, and finally plane delta versus software overlay.
/// `cursor_disposition_branch_precedence_is_pinned` fixes each edge.
pub(crate) fn cursor_output_disposition_for_primary_state(
    arbitration: &mut NativeCursorOutputArbitration,
    policy: NativeCursorSchedulingPolicy,
    now_ns: u64,
    primary: NativeCursorPrimaryState,
    hardware_usable: bool,
) -> NativeCursorOutputDisposition {
    let disposition = if !arbitration.pending() {
        NativeCursorOutputDisposition::Noop
    } else if policy == NativeCursorSchedulingPolicy::Software {
        NativeCursorOutputDisposition::SoftwareOverlay
    } else if policy == NativeCursorSchedulingPolicy::Piggyback
        && (primary.primary_scene_work_pending
            || primary.ready_primary_carrier_attachable
            || primary.primary_target_owned
            || primary.primary_worker_queued
            || primary.primary_kernel_submitted)
    {
        NativeCursorOutputDisposition::PiggybackPrimary
    } else if primary.ready_primary_carrier_attachable && !primary.primary_kernel_submitted {
        NativeCursorOutputDisposition::PiggybackPrimary
    } else if policy == NativeCursorSchedulingPolicy::Auto
        && arbitration.planning_retry_ns.is_some()
    {
        // A planning timer authorizes opportunity recomputation only. It is
        // never authority to submit a cursor plane transaction without a
        // real KMS service opportunity.
        NativeCursorOutputDisposition::Noop
    } else if policy == NativeCursorSchedulingPolicy::Auto
        && hardware_usable
        && arbitration.vrr_piggyback_held(now_ns)
    {
        NativeCursorOutputDisposition::DeferForPrimary
    } else if !arbitration.due(now_ns) {
        if arbitration.primary_response_window_open {
            NativeCursorOutputDisposition::DeferForPrimary
        } else {
            NativeCursorOutputDisposition::Noop
        }
    } else if policy == NativeCursorSchedulingPolicy::Auto
        && hardware_usable
        && !arbitration.software_overlay_pending
        && !primary.physical_admission.permits_submit_at(now_ns)
    {
        // Freshness remains overdue; synchronous transport retains the
        // physical target and waits on its separate admission timer.
        NativeCursorOutputDisposition::Noop
    } else if primary.primary_target_owned
        || primary.primary_worker_queued
        || primary.primary_kernel_submitted
        || !primary.independent_kms_admission
    {
        NativeCursorOutputDisposition::DeferForPrimary
    } else if hardware_usable && !arbitration.software_overlay_pending {
        NativeCursorOutputDisposition::SubmitPlaneDelta
    } else {
        NativeCursorOutputDisposition::SoftwareOverlay
    };
    arbitration.note_policy_disposition(policy, primary, disposition);
    disposition
}

impl NativeCursorPreference {
    pub(crate) fn from_env() -> Self {
        match std::env::var("OBLIVION_ONE_CURSOR") {
            Ok(value) if matches!(value.as_str(), "hardware" | "hw" | "drm") => Self::Hardware,
            Ok(value) if matches!(value.as_str(), "software" | "sw" | "cpu") => Self::Software,
            Ok(value) if value == "auto" => Self::Auto,
            Ok(value) => {
                eprintln!("native cursor: unknown OBLIVION_ONE_CURSOR={value:?}; using auto");
                Self::Auto
            }
            Err(_) => Self::Auto,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hardware => "hardware",
            Self::Software => "software",
        }
    }
}

#[derive(Debug)]
pub(crate) struct NativePointerConstraintBackend {
    pub(crate) active: Option<NativePointerConstraint>,
    pub(crate) cursor_visible: bool,
}

pub(crate) fn native_pointer_debug_log_lazy(message: impl FnOnce() -> String) {
    crate::pointer_debug::log_lazy(message);
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NativePointerConstraint {
    pub(crate) id: PointerConstraintBackendId,
    pub(crate) mode: PointerConstraintMode,
    pub(crate) anchor: CompositorOutputPosition,
    pub(crate) region: Option<OutputRegion>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct NativePointerConstraintBackendAction {
    pub(crate) activated: Option<NativePointerConstraint>,
    pub(crate) deactivated: Option<PointerConstraintBackendId>,
    pub(crate) deactivated_mode: Option<PointerConstraintMode>,
    pub(crate) failed: Option<(PointerConstraintBackendId, &'static str)>,
    pub(crate) restore_position: Option<CompositorOutputPosition>,
    pub(crate) restore_origin: Option<PointerWarpOrigin>,
    pub(crate) cursor_position: Option<CompositorOutputPosition>,
    pub(crate) cursor_position_origin: Option<PointerWarpOrigin>,
    pub(crate) cursor_visibility_changed: Option<bool>,
    pub(crate) region_resolution_timing: Option<PointerConstraintRegionResolutionTiming>,
}

impl NativePointerConstraintBackend {
    pub(crate) fn new() -> Self {
        Self {
            active: None,
            cursor_visible: true,
        }
    }

    pub(crate) fn active_locked(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|constraint| constraint.mode == PointerConstraintMode::Locked)
    }

    pub(crate) fn active_backend_id(&self) -> Option<PointerConstraintBackendId> {
        self.active.as_ref().map(|constraint| constraint.id)
    }

    pub(crate) fn active_constraint_state(&self) -> NativePointerConstraintState {
        match self.active.as_ref() {
            Some(NativePointerConstraint {
                mode: PointerConstraintMode::Locked,
                anchor,
                ..
            }) => NativePointerConstraintState::Locked { anchor: *anchor },
            Some(NativePointerConstraint {
                mode: PointerConstraintMode::Confined,
                region: Some(region),
                ..
            }) => NativePointerConstraintState::Confined {
                region: region.clone(),
            },
            _ => NativePointerConstraintState::None,
        }
    }

    pub(crate) fn handle_request(
        &mut self,
        request: PointerConstraintBackendRequest,
        cursor_position: CompositorOutputPosition,
    ) -> NativePointerConstraintBackendAction {
        match request {
            PointerConstraintBackendRequest::ActivateLocked { id } => {
                self.activate_locked(id, cursor_position)
            }
            PointerConstraintBackendRequest::ActivateConfined {
                id,
                region,
                region_resolution_timing,
            } => self.activate_confined(id, cursor_position, region, region_resolution_timing),
            PointerConstraintBackendRequest::UpdateConfinedRegion { id, region } => {
                self.update_confined_region(id, cursor_position, region)
            }
            PointerConstraintBackendRequest::Deactivate {
                id,
                restore_position,
                restore_origin,
            } => self.deactivate(id, restore_position, restore_origin),
            PointerConstraintBackendRequest::WarpPointer { position, origin } => {
                if self.active_locked() {
                    native_pointer_debug_log_lazy(|| {
                        format!(
                            "backend warp ignored reason=active_lock position=({},{})",
                            position.x, position.y
                        )
                    });
                    return NativePointerConstraintBackendAction::default();
                }
                let constraint = self.active_constraint_state();
                let final_position = constraint.constrain_position(position);
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "backend warp constraint={:?} requested=({},{}) final=({},{})",
                        constraint, position.x, position.y, final_position.x, final_position.y
                    )
                });
                NativePointerConstraintBackendAction {
                    cursor_position: Some(final_position),
                    cursor_position_origin: Some(origin),
                    ..NativePointerConstraintBackendAction::default()
                }
            }
            PointerConstraintBackendRequest::ApplyCursorVisibility { visible } => {
                if self.cursor_visible == visible {
                    NativePointerConstraintBackendAction::default()
                } else {
                    self.cursor_visible = visible;
                    NativePointerConstraintBackendAction {
                        cursor_visibility_changed: Some(visible),
                        ..NativePointerConstraintBackendAction::default()
                    }
                }
            }
        }
    }

    pub(crate) fn handle_resolved_request(
        &mut self,
        request: PointerConstraintBackendRequest,
        cursor_position: CompositorOutputPosition,
        locked_anchor: Option<CompositorOutputPosition>,
    ) -> NativePointerConstraintBackendAction {
        match request {
            PointerConstraintBackendRequest::ActivateLocked { id } => {
                self.activate_locked(id, locked_anchor.unwrap_or(cursor_position))
            }
            request => self.handle_request(request, cursor_position),
        }
    }

    pub(crate) fn activate_locked(
        &mut self,
        id: PointerConstraintBackendId,
        anchor: CompositorOutputPosition,
    ) -> NativePointerConstraintBackendAction {
        if let Some(active) = self.active.as_ref() {
            if active.id == id {
                return NativePointerConstraintBackendAction::default();
            }
            return NativePointerConstraintBackendAction {
                failed: Some((id, "native pointer constraint already active")),
                ..NativePointerConstraintBackendAction::default()
            };
        }
        let constraint = NativePointerConstraint {
            id,
            mode: PointerConstraintMode::Locked,
            anchor,
            region: None,
        };
        self.active = Some(constraint.clone());
        NativePointerConstraintBackendAction {
            activated: Some(constraint),
            ..NativePointerConstraintBackendAction::default()
        }
    }

    pub(crate) fn activate_confined(
        &mut self,
        id: PointerConstraintBackendId,
        anchor: CompositorOutputPosition,
        region: OutputRegion,
        region_resolution_timing: Option<PointerConstraintRegionResolutionTiming>,
    ) -> NativePointerConstraintBackendAction {
        if let Some(active) = self.active.as_ref() {
            if active.id == id {
                return NativePointerConstraintBackendAction::default();
            }
            return NativePointerConstraintBackendAction {
                failed: Some((id, "native pointer constraint already active")),
                ..NativePointerConstraintBackendAction::default()
            };
        }
        let constraint = NativePointerConstraint {
            id,
            mode: PointerConstraintMode::Confined,
            anchor,
            region: Some(region),
        };
        self.active = Some(constraint.clone());
        NativePointerConstraintBackendAction {
            activated: Some(constraint),
            region_resolution_timing,
            ..NativePointerConstraintBackendAction::default()
        }
    }

    pub(crate) fn deactivate(
        &mut self,
        id: PointerConstraintBackendId,
        restore_position: Option<CompositorOutputPosition>,
        restore_origin: Option<PointerWarpOrigin>,
    ) -> NativePointerConstraintBackendAction {
        let Some(active) = self.active.as_ref().cloned() else {
            return NativePointerConstraintBackendAction::default();
        };
        if active.id != id {
            return NativePointerConstraintBackendAction::default();
        }
        self.active = None;
        let restore_position = (active.mode == PointerConstraintMode::Locked)
            .then_some(restore_position)
            .flatten();
        let restore_origin = restore_position
            .is_some()
            .then_some(restore_origin)
            .flatten();
        NativePointerConstraintBackendAction {
            deactivated: Some(id),
            deactivated_mode: Some(active.mode),
            restore_position,
            restore_origin,
            ..NativePointerConstraintBackendAction::default()
        }
    }

    pub(crate) fn update_confined_region(
        &mut self,
        id: PointerConstraintBackendId,
        cursor_position: CompositorOutputPosition,
        region: OutputRegion,
    ) -> NativePointerConstraintBackendAction {
        let Some(active) = self.active.as_mut() else {
            return NativePointerConstraintBackendAction::default();
        };
        if active.id != id || active.mode != PointerConstraintMode::Confined {
            return NativePointerConstraintBackendAction::default();
        }
        active.region = Some(region.clone());
        let constrained = region.closest_point(cursor_position);
        NativePointerConstraintBackendAction {
            cursor_position: (constrained != cursor_position).then_some(constrained),
            cursor_position_origin: (constrained != cursor_position)
                .then_some(PointerWarpOrigin::ConfinedRegionCorrection),
            ..NativePointerConstraintBackendAction::default()
        }
    }
}

impl Default for NativePointerConstraintBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeFrameRenderer {
    pub(crate) fn render_server_frame(
        &mut self,
        width: u32,
        height: u32,
        resolved_scene: &ResolvedNativeFrameScene<'_>,
        server: &OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
    ) -> NativeRenderedFrame<'_> {
        self.scene_renderer
            .set_decoration_instances(&resolved_scene.decorations);
        self.scene_renderer
            .set_popup_surface_ids(&resolved_scene.popup_surface_ids);
        self.scene_renderer.set_presentation_projection_with_clips(
            &resolved_scene.presentation.opacities,
            &resolved_scene.presentation.clips,
            resolved_scene
                .surfaces
                .iter()
                .map(|surface| surface.surface_id)
                .zip(
                    resolved_scene
                        .presentation_owner_root_surface_ids
                        .iter()
                        .copied(),
                ),
        );
        let cursor = CursorFrameSnapshot::resolve(server, input_state, cursor_mode);
        self.render_frame(NativeFrameRequest {
            width,
            height,
            surfaces: resolved_scene.surfaces.as_ref(),
            external_overlay_surface_ids: resolved_scene.external_overlay_surface_ids.clone(),
            special_workspace_dim: resolved_scene.special_workspace_dim,
            visual_state: cursor.visual_state(),
            render_generation: resolved_scene.render_generation,
            client_cursor: cursor.software_client(),
        })
    }

    pub(crate) fn render_frame(
        &mut self,
        request: NativeFrameRequest<'_>,
    ) -> NativeRenderedFrame<'_> {
        let NativeFrameRequest {
            width,
            height,
            surfaces,
            visual_state,
            render_generation,
            client_cursor,
            external_overlay_surface_ids,
            special_workspace_dim,
        } = request;
        let pixel_count = width.saturating_mul(height) as usize;
        self.frame.resize(pixel_count, 0);
        self.scene_renderer
            .compose_reusing_frame(DesktopComposeRequest {
                frame: &mut self.frame,
                frame_width: width,
                frame_height: height,
                output_scale: 1.0,
                surfaces,
                external_overlay_surface_ids,
                special_workspace_dim,
                content_generation: native_scene_content_generation(render_generation),
                visual_state,
                client_cursor,
            });
        NativeRenderedFrame {
            pixels: &self.frame,
            scene_rebuild_kind: self.scene_renderer.last_rebuild_kind(),
            frame_copy_kind: self.scene_renderer.last_frame_copy_kind(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn egl_scene_draw_request<'a>(
        &mut self,
        width: u32,
        height: u32,
        resolved_scene: &'a ResolvedNativeFrameScene<'_>,
        server: &'a OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        current_damage: Option<OutputDamage>,
    ) -> EglSceneDrawRequest<'a> {
        // Compatibility painting remains synchronous and borrows this exact
        // compositor state. Atomic rendering and capture use
        // FrozenNativeRenderFrame instead.
        let cursor = CursorFrameSnapshot::resolve(server, input_state, cursor_mode);
        let client_cursor = cursor.software_client();
        let surface_resource_sync_states = server.surface_resource_sync_states(
            resolved_scene
                .surfaces
                .iter()
                .map(|surface| surface.surface_id)
                .chain(client_cursor.map(|cursor| cursor.surface.surface_id)),
        );
        let lifecycle_surface_resource_sync_states = server.surface_resource_sync_states(
            resolved_scene
                .lifecycle_surfaces
                .iter()
                .map(|surface| surface.surface_id),
        );
        let mut surface_resource_sync_states = surface_resource_sync_states;
        surface_resource_sync_states.extend(lifecycle_surface_resource_sync_states);
        let presentation_visual_signature =
            resolved_scene.presentation.presentation_visual_signature();
        #[allow(unused_mut)] // Mutable only with the optional wallpaper backend.
        let mut request = project_egl_scene_draw_request(
            width,
            height,
            resolved_scene,
            presentation_visual_signature,
            cursor.visual_state(),
            client_cursor,
            current_damage,
            surface_resource_sync_states,
            None,
        );
        #[cfg(feature = "wallpaper-runtime")]
        {
            request.wallpaper_output = wallpaper_output_for_server(server);
        }
        request
    }
}

#[cfg(feature = "wallpaper-runtime")]
fn wallpaper_output_for_server(
    server: &OwnCompositorServer,
) -> Option<(u64, Option<u32>, bool, u32, f32, bool)> {
    if !crate::egl_renderer::wallpaper::provider_may_render()
        && !crate::egl_renderer::wallpaper_color::enabled()
        && !crate::egl_renderer::static_wallpaper::enabled()
    {
        return None;
    }
    let output = server.presenting_output_id()?;
    let locked = server.session_content_hidden();
    let lock_backdrop = locked || server.fullscreen_unlock_uses_lock_backdrop();
    Some((
        output.get(),
        server.paper_wallpaper_surface_id(),
        if locked {
            lock_wallpaper_animation_visible(server, output)
        } else {
            !lock_backdrop && !server.wallpaper_fullscreen_dominant()
        },
        server
            .logical_output_refresh_millihz(output)
            .unwrap_or(60_000),
        server.login_wallpaper_zoom(),
        lock_backdrop,
    ))
}

#[cfg(feature = "wallpaper-runtime")]
pub(super) fn lock_wallpaper_animation_visible(server: &OwnCompositorServer, output: OutputId) -> bool {
    crate::egl_renderer::static_wallpaper::enabled()
        && crate::egl_renderer::wallpaper::managed::plays_while_locked()
        && server.lock_surface_shows_backdrop(output)
        && !crate::egl_renderer::static_wallpaper::has_lock_override()
}

#[cfg(feature = "wallpaper-runtime")]
pub(super) fn wallpaper_pointer_sample(
    server: &OwnCompositorServer,
    input: &NativeInputState,
    output: OutputId,
) -> crate::egl_renderer::wallpaper::PointerSample {
    use crate::native_output::input::ModifierMask;
    // Position is global to support parallax behind windows. Keyboard state is
    // only relevant while Paper owns pointer focus.
    let focused = server.wallpaper_pointer_target() == Some(output);
    let mask = if focused {
        input.active_modifier_mask()
    } else {
        ModifierMask::EMPTY
    };
    let modifiers = u32::from(mask.contains(ModifierMask::SHIFT))
        | (u32::from(mask.contains(ModifierMask::CTRL)) << 1)
        | (u32::from(mask.contains(ModifierMask::ALT)) << 2)
        | (u32::from(mask.contains(ModifierMask::SUPER)) << 3);
    server
        .logical_output_rect(output)
        .map_or_else(Default::default, |rect| {
            crate::egl_renderer::wallpaper::PointerSample::from_logical(
                server.last_pointer_position(),
                rect,
                modifiers,
            )
            .with_focus(focused)
        })
}

/// The renderer-facing identity of one frozen native frame. These are the
/// source identities already carried by the resolved scene and its owned
/// cursor/journal snapshots; this is diagnostic evidence, not new authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrozenRenderSnapshotIdentity {
    pub(crate) render_generation: u64,
    pub(crate) scene_generation: u64,
    pub(crate) scene_identity_signature: u64,
    pub(crate) presentation_visual_signature: u64,
    pub(crate) lifecycle_signature: u64,
    pub(crate) visual_state: DesktopVisualState,
    pub(crate) client_cursor: Option<FrozenClientCursorIdentity>,
    pub(crate) surface_resource_sync_signature: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrozenClientCursorIdentity {
    pub(crate) surface_id: u32,
    pub(crate) scene_node_id: SceneNodeId,
    pub(crate) generation: u64,
    pub(crate) commit_sequence: u64,
    pub(crate) buffer_id: u64,
    pub(crate) logical_x: i32,
    pub(crate) logical_y: i32,
    pub(crate) hotspot_x: i32,
    pub(crate) hotspot_y: i32,
}

/// An owned client cursor commit. Cloning its `RenderableSurface` retains the
/// existing Arc-backed SHM pixels or DMA-BUF descriptors instead of copying
/// buffer storage.
#[derive(Debug)]
pub(crate) struct OwnedClientCursorRenderState {
    surface: RenderableSurface,
    scene_node_id: SceneNodeId,
    logical_x: i32,
    logical_y: i32,
    hotspot_x: i32,
    hotspot_y: i32,
}

impl OwnedClientCursorRenderState {
    fn from_render_state(state: ClientCursorRenderState<'_>) -> Self {
        Self {
            surface: state.surface.clone(),
            scene_node_id: state.scene_node_id,
            logical_x: state.logical_x,
            logical_y: state.logical_y,
            hotspot_x: state.hotspot_x,
            hotspot_y: state.hotspot_y,
        }
    }

    pub(crate) fn as_render_state(&self) -> ClientCursorRenderState<'_> {
        ClientCursorRenderState {
            surface: &self.surface,
            scene_node_id: self.scene_node_id,
            logical_x: self.logical_x,
            logical_y: self.logical_y,
            hotspot_x: self.hotspot_x,
            hotspot_y: self.hotspot_y,
        }
    }

    fn identity(&self) -> FrozenClientCursorIdentity {
        FrozenClientCursorIdentity {
            surface_id: self.surface.surface_id,
            scene_node_id: self.scene_node_id,
            generation: self.surface.generation,
            commit_sequence: self.surface.commit_sequence.0,
            buffer_id: self.surface.buffer_id().get(),
            logical_x: self.logical_x,
            logical_y: self.logical_y,
            hotspot_x: self.hotspot_x,
            hotspot_y: self.hotspot_y,
        }
    }
}

/// Output-local cursor source and delivery captured together. A software
/// client surface and a theme sprite are mutually exclusive by construction.
struct CursorFrameSnapshot<'a> {
    presentation: oblivion_one::compositor::CursorPresentation<'a>,
    position: (i32, i32),
    mode: NativeCursorRenderMode,
}
impl<'a> CursorFrameSnapshot<'a> {
    fn resolve(server: &'a OwnCompositorServer, input: &NativeInputState, mode: NativeCursorRenderMode) -> Self {
        Self { presentation: super::cursor_cycle::cursor_presentation_for_output(server, input),
            position: input.cursor_position(), mode }
    }
    fn software_client(&self) -> Option<ClientCursorRenderState<'a>> {
        match self.presentation {
            oblivion_one::compositor::CursorPresentation::ClientSurface(cursor) if self.mode.is_software() => Some(cursor),
            _ => None,
        }
    }
    fn visual_state(&self) -> DesktopVisualState {
        use oblivion_one::compositor::CursorPresentation;
        match self.presentation {
            CursorPresentation::Hidden | CursorPresentation::ClientSurface(_) => DesktopVisualState::wallpaper_only(),
            _ if self.mode.is_software() => DesktopVisualState::with_cursor(self.position.0, self.position.1),
            _ => DesktopVisualState::wallpaper_only(),
        }
    }
    fn hardware_capture(&self) -> Option<FrozenCaptureCursor> {
        use oblivion_one::compositor::CursorPresentation;
        if self.mode != NativeCursorRenderMode::Hardware { return None; }
        match self.presentation {
            CursorPresentation::Hidden => None,
            CursorPresentation::ClientSurface(cursor) => Some(FrozenCaptureCursor::Client(Box::new(
                OwnedClientCursorRenderState::from_render_state(cursor)))),
            _ => Some(FrozenCaptureCursor::Theme { x: self.position.0, y: self.position.1 }),
        }
    }
}

/// A complete, single-use input to native scene rendering. It owns the
/// resolved scene and every renderer-visible value formerly fetched from live
/// compositor/input state at request construction time.
#[derive(Debug)]
pub(crate) struct FrozenNativeRenderFrame {
    pub(crate) primary_coverage: crate::egl_renderer::primary_coverage::PrimaryCoverage,
    pub(crate) scene: ResolvedNativeFrameScene<'static>,
    width: u32,
    height: u32,
    visual_state: DesktopVisualState,
    client_cursor: Option<OwnedClientCursorRenderState>,
    pub(crate) surface_resource_sync_states: Vec<SurfaceResourceSyncState>,
    current_damage: Option<OutputDamage>,
    presentation_visual_signature: u64,
    #[allow(dead_code, reason = "Reserved snapshot metadata")]
    pub(crate) identity: FrozenRenderSnapshotIdentity,
    projection_consumed: bool,
    capture_cursor: bool,
    #[cfg(feature = "wallpaper-runtime")]
    wallpaper_output: Option<(u64, Option<u32>, bool, u32, f32, bool)>,
    /// Client DMA-BUFs to fill from this frame once it is composited.
    pub(crate) screencopy_targets: Vec<crate::native_output::gpu_screencopy::GpuScreencopyTarget>,
    /// Cursor the `overlay_cursor` screencopy targets add to their copies.
    capture_cursor_overlay: Option<FrozenCaptureCursor>,
    hardware_capture_candidate: Option<FrozenCaptureCursor>,
}

/// The cursor a cursor-overlay screencopy adds to its copy while the output
/// shows the cursor on the hardware plane, frozen with the frame.
#[derive(Debug)]
enum FrozenCaptureCursor {
    /// The active theme or shape cursor image at this pointer position.
    Theme { x: i32, y: i32 },
    /// The client's cursor surface.
    Client(Box<OwnedClientCursorRenderState>),
}

impl FrozenNativeRenderFrame {
    pub(crate) fn freeze(
        width: u32,
        height: u32,
        scene: ResolvedNativeFrameScene<'static>,
        server: &OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        current_damage: Option<OutputDamage>,
    ) -> Self {
        // This is the final read of live cursor visibility/input state for this
        // render request. The EGL renderer only sees the frozen values below.
        let cursor = CursorFrameSnapshot::resolve(server, input_state, cursor_mode);
        let visual_state = cursor.visual_state();
        let client_cursor = cursor.software_client().map(OwnedClientCursorRenderState::from_render_state);
        let hardware_capture = cursor.hardware_capture();

        let mut surface_resource_sync_states = server.surface_resource_sync_states(
            scene
                .surfaces
                .iter()
                .map(|surface| surface.surface_id)
                .chain(
                    client_cursor
                        .as_ref()
                        .map(|cursor| cursor.surface.surface_id),
                ),
        );
        surface_resource_sync_states.extend(
            server.surface_resource_sync_states(
                scene
                    .lifecycle_surfaces
                    .iter()
                    .map(|surface| surface.surface_id),
            ),
        );

        let mut frozen = Self::from_snapshot_parts(
            width,
            height,
            scene,
            visual_state,
            client_cursor,
            surface_resource_sync_states,
            current_damage,
        );
        frozen.hardware_capture_candidate = hardware_capture;
        #[cfg(feature = "wallpaper-runtime")]
        {
            frozen.wallpaper_output = wallpaper_output_for_server(server);
        }
        frozen
    }

    fn from_snapshot_parts(
        width: u32,
        height: u32,
        scene: ResolvedNativeFrameScene<'static>,
        visual_state: DesktopVisualState,
        client_cursor: Option<OwnedClientCursorRenderState>,
        surface_resource_sync_states: Vec<SurfaceResourceSyncState>,
        current_damage: Option<OutputDamage>,
    ) -> Self {
        let presentation_visual_signature = scene.presentation.presentation_visual_signature();
        let identity = FrozenRenderSnapshotIdentity {
            render_generation: scene.render_generation,
            scene_generation: scene.effects.generation,
            scene_identity_signature: scene.scene_identity_signature(),
            presentation_visual_signature,
            lifecycle_signature: scene.lifecycle_snapshot.signature,
            visual_state,
            client_cursor: client_cursor
                .as_ref()
                .map(OwnedClientCursorRenderState::identity),
            surface_resource_sync_signature: surface_resource_sync_signature(
                &surface_resource_sync_states,
            ),
        };

        Self {
            primary_coverage: Default::default(),
            scene,
            width,
            height,
            visual_state,
            client_cursor,
            surface_resource_sync_states,
            current_damage,
            presentation_visual_signature,
            identity,
            projection_consumed: false,
            capture_cursor: false,
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper_output: None,
            screencopy_targets: Vec::new(),
            capture_cursor_overlay: None,
            hardware_capture_candidate: None,
        }
    }

    /// Freeze the cursor this frame's `overlay_cursor` screencopy targets add
    /// to their copies. Only a frame whose output shows the cursor on the
    /// hardware plane needs one: a software-composited slot already holds the
    /// cursor, and a hidden cursor (a client's null cursor, for one) stays
    /// hidden in captures too.
    pub(crate) fn freeze_capture_cursor_overlay(
        &mut self,
        server: &OwnCompositorServer,
        _input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
    ) {
        if cursor_mode != NativeCursorRenderMode::Hardware
            || !self.screencopy_targets.iter().any(crate::native_output::gpu_screencopy::GpuScreencopyTarget::overlay_cursor)
        {
            self.capture_cursor_overlay = None;
            self.hardware_capture_candidate = None;
            return;
        }
        // Source, position and buffer were frozen with the original frame.
        // Do not re-read a newer seat cursor here.
        self.capture_cursor_overlay = self.hardware_capture_candidate.take();
        if let Some(FrozenCaptureCursor::Client(cursor)) = &self.capture_cursor_overlay {
            self.surface_resource_sync_states.extend(
                server.surface_resource_sync_states(std::iter::once(cursor.surface.surface_id)),
            );
        }
    }

    /// Keep the cursor in a private screen capture (wlr-screencopy
    /// `overlay_cursor`); captures strip it by default.
    pub(crate) fn with_capture_cursor(mut self, capture_cursor: bool) -> Self {
        self.capture_cursor = capture_cursor;
        self
    }

    pub(crate) const fn capture_cursor(&self) -> bool {
        self.capture_cursor
    }

    /// Borrow the frozen scene exactly once. Damage and resource-journal
    /// authority are transferred into the request without cloning.
    pub(crate) fn draw_request(
        &mut self,
        frame_id: Option<u64>,
    ) -> Option<EglSceneDrawRequest<'_>> {
        if self.projection_consumed {
            return None;
        }
        self.projection_consumed = true;

        let scene = &self.scene;
        let client_cursor = self
            .client_cursor
            .as_ref()
            .map(OwnedClientCursorRenderState::as_render_state);
        let mut request = project_egl_scene_draw_request(
            self.width,
            self.height,
            scene,
            self.presentation_visual_signature,
            self.visual_state,
            client_cursor,
            self.current_damage.take(),
            std::mem::take(&mut self.surface_resource_sync_states),
            frame_id,
        );
        #[cfg(feature = "wallpaper-runtime")]
        {
            request.wallpaper_output = self.wallpaper_output;
        }
        request.capture_cursor = self
            .capture_cursor_overlay
            .as_ref()
            .map(|cursor| match cursor {
                FrozenCaptureCursor::Theme { x, y } => CaptureCursorOverlay::Theme { x: *x, y: *y },
                FrozenCaptureCursor::Client(cursor) => {
                    CaptureCursorOverlay::Client(cursor.as_render_state())
                }
            });
        Some(request)
    }
}

#[allow(dead_code)]
fn assert_frozen_native_render_frame_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<FrozenNativeRenderFrame>();
}

/// Effect visual groups come from the compositor's own grouping of its
/// active scene, but the renderer numbers its groups over this frame's scene
/// (without external overlays, with retained exits). The two can diverge, and
/// an effect then takes the presentation opacity and clip of an unrelated
/// group: the taskbar blur faded out with a closing window. Renumber them
/// against the renderer's scene; effects anchored on external surfaces get no
/// group.
fn remap_effect_visual_groups_to_scene(
    instances: &mut [oblivion_one::compositor::ResolvedEffectInstance],
    shared_backdrop_point: &mut Option<oblivion_one::compositor::SharedBackdropPoint>,
    surfaces: &[RenderableSurface],
    decorations: &[DecorationRenderInstance],
    popup_surface_ids: &[u32],
    external_overlay_surface_ids: &[u32],
) {
    let base_surfaces = surfaces
        .iter()
        .filter(|surface| !external_overlay_surface_ids.contains(&surface.surface_id))
        .cloned()
        .collect::<Vec<_>>();
    let groups = oblivion_one::compositor::WindowVisualGroup::stack_order_with_popups(
        &base_surfaces,
        decorations,
        popup_surface_ids,
    );
    let mut group_by_surface = HashMap::new();
    for (index, group) in groups.iter().enumerate() {
        let id = oblivion_one::compositor::VisualGroupId::new(
            u32::try_from(index)
                .unwrap_or(u32::MAX - 1)
                .saturating_add(1),
        );
        for &surface_index in group.surface_indices() {
            if let Some(surface) = base_surfaces.get(surface_index) {
                group_by_surface.insert(surface.surface_id, id);
            }
        }
    }
    let scene_group = |surface_id: u32| {
        if external_overlay_surface_ids.contains(&surface_id) {
            Some(None)
        } else {
            group_by_surface.get(&surface_id).copied()
        }
    };
    for instance in instances {
        let surface_id = match instance.anchor {
            oblivion_one::compositor::EffectAnchor::BeforeSurface(surface_id)
            | oblivion_one::compositor::EffectAnchor::ReplaceSurface(surface_id)
            | oblivion_one::compositor::EffectAnchor::AfterSurface(surface_id) => surface_id,
            oblivion_one::compositor::EffectAnchor::OutputPostProcess => continue,
        };
        if let Some(group) = scene_group(surface_id) {
            instance.visual_group = group;
        }
    }
    if let Some(point) = shared_backdrop_point.as_mut() {
        let surface_id = match point.anchor {
            oblivion_one::compositor::EffectAnchor::BeforeSurface(surface_id)
            | oblivion_one::compositor::EffectAnchor::ReplaceSurface(surface_id)
            | oblivion_one::compositor::EffectAnchor::AfterSurface(surface_id) => Some(surface_id),
            oblivion_one::compositor::EffectAnchor::OutputPostProcess => None,
        };
        match surface_id.and_then(scene_group) {
            Some(Some(group)) => point.visual_group = group,
            Some(None) => *shared_backdrop_point = None,
            None => {}
        }
    }
}

fn lifecycle_marker_insertions(
    server: &OwnCompositorServer,
    surfaces: &[RenderableSurface],
    owner_roots: &[u32],
    decorations: &[DecorationRenderInstance],
    popup_surface_ids: &[u32],
    external_overlay_surface_ids: &[u32],
    lifecycle: &LifecycleSceneSample,
    canonical_owner_roots: &[u32],
    exits: &[oblivion_one::compositor::WindowExitRenderGroup],
) -> Vec<(
    oblivion_one::presentation_animation::PresentationRetainedVisualIdentity,
    usize,
)> {
    assert_eq!(surfaces.len(), owner_roots.len());
    let (base_surfaces, base_owner_roots): (Vec<_>, Vec<_>) = surfaces
        .iter()
        .zip(owner_roots.iter().copied())
        .filter(|(surface, _)| !external_overlay_surface_ids.contains(&surface.surface_id))
        .map(|(surface, owner_root)| (surface.clone(), owner_root))
        .unzip();
    let groups = oblivion_one::compositor::WindowVisualGroup::stack_order_with_popups(
        &base_surfaces,
        decorations,
        popup_surface_ids,
    );

    let mut root_orders = std::collections::HashMap::new();
    let mut canonical_roots = Vec::new();
    for root_surface_id in canonical_owner_roots.iter().copied() {
        if canonical_roots.contains(&root_surface_id) {
            continue;
        }
        canonical_roots.push(root_surface_id);
        let stable_order = canonical_roots.len().saturating_sub(1);
        let (scene_band, layer_rank, stack_position, _) =
            server.native_scene_root_stack_key(root_surface_id, stable_order);
        root_orders.insert(
            root_surface_id,
            oblivion_one::compositor::window_exit_stack_order_key(
                scene_band,
                layer_rank,
                stack_position,
                false,
                stable_order,
            ),
        );
    }
    for (stable_order, exit) in exits.iter().enumerate() {
        let painter = exit.content.painter_order;
        root_orders.insert(
            exit.content.root_surface_id,
            oblivion_one::compositor::window_exit_stack_order_key(
                painter.scene_band,
                painter.layer_rank,
                painter.stack_position,
                true,
                stable_order,
            ),
        );
    }

    let group_orders = groups
        .iter()
        .enumerate()
        .map(|(group_index, group)| {
            let owner_root = base_owner_roots
                .get(
                    base_surfaces
                        .iter()
                        .position(|surface| surface.surface_id == group.root_surface_id())
                        .unwrap_or(usize::MAX),
                )
                .copied()
                .unwrap_or_else(|| group.root_surface_id());
            root_orders.get(&owner_root).copied().unwrap_or_else(|| {
                let (scene_band, layer_rank, stack_position, _) =
                    server.native_scene_root_stack_key(owner_root, group_index);
                oblivion_one::compositor::window_exit_stack_order_key(
                    scene_band,
                    layer_rank,
                    stack_position,
                    false,
                    group_index,
                )
            })
        })
        .collect::<Vec<_>>();

    let mut placements = lifecycle
        .samples
        .iter()
        .map(|sample| {
            let order = sample.painter_order;
            let stable_order = usize::try_from(order.stable_order).unwrap_or(usize::MAX);
            // A Lamp genie flows into the Dock, so it paints above Top-layer
            // surfaces (and below Overlay-layer surfaces and the cursor).
            let (scene_band, layer_rank) = oblivion_one::compositor::lifecycle_marker_scene_band(
                sample.effect,
                order.scene_band,
                order.layer_rank,
            );
            let marker_order = oblivion_one::compositor::window_exit_stack_order_key(
                scene_band,
                layer_rank,
                order.stack_position,
                true,
                stable_order,
            );
            let insertion_group = group_orders
                .iter()
                .position(|group_order| *group_order > marker_order)
                .unwrap_or(group_orders.len());
            (sample.presentation_identity, insertion_group, marker_order)
        })
        .collect::<Vec<_>>();
    placements.sort_by_key(|(_, insertion_group, marker_order)| (*insertion_group, *marker_order));
    placements
        .into_iter()
        .map(|(identity, insertion_group, _)| (identity, insertion_group))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn project_egl_scene_draw_request<'a>(
    width: u32,
    height: u32,
    scene: &'a ResolvedNativeFrameScene<'_>,
    presentation_visual_signature: u64,
    visual_state: DesktopVisualState,
    client_cursor: Option<ClientCursorRenderState<'a>>,
    current_damage: Option<OutputDamage>,
    surface_resource_sync_states: Vec<SurfaceResourceSyncState>,
    frame_id: Option<u64>,
) -> EglSceneDrawRequest<'a> {
    let (width, height) = scene
        .window_preview
        .map_or((width, height), |image| (image.width, image.height));
    EglSceneDrawRequest {
        #[cfg(feature = "wallpaper-runtime")]
        wallpaper_output: None,
        window_preview: scene.window_preview,
        width,
        height,
        surfaces: scene.surfaces.as_ref(),
        external_overlay_surface_ids: &scene.external_overlay_surface_ids,
        special_workspace_dim: scene.special_workspace_dim,
        wallpaper_echo: scene.wallpaper_echo.as_ref(),
        resize_morphs: &scene.resize_morphs,
        popup_surface_ids: scene.popup_surface_ids.as_ref(),
        content_generation: native_scene_content_generation(scene.render_generation),
        frame_id,
        render_generation: Some(scene.render_generation),
        scene_generation: scene.effects.generation,
        scene_signature: scene.scene_identity_signature(),
        visual_state,
        output_scale: 1.0,
        decoration_instances: &scene.decorations,
        window_corners: &scene.window_corners,
        window_shadow_style: scene.window_shadow_style,
        effects: &scene.effects,
        presentation_visual_signature,
        presentation_opacities: &scene.presentation.opacities,
        presentation_clips: &scene.presentation.clips,
        presentation_owner_root_surface_ids: scene.presentation_owner_root_surface_ids.as_ref(),
        client_cursor,
        capture_cursor: None,
        current_damage,
        surface_resource_sync_states,
        lifecycle: &scene.lifecycle,
        lifecycle_marker_insertions: &scene.lifecycle_marker_insertions,
        lifecycle_surfaces: &scene.lifecycle_surfaces,
        lifecycle_decorations: &scene.lifecycle_decorations,
    }
}

fn surface_resource_sync_signature(states: &[SurfaceResourceSyncState]) -> u64 {
    let mut signature = 0xcbf2_9ce4_8422_2325_u64;
    let mut mix = |value: u64| {
        signature ^= value;
        signature = signature.wrapping_mul(0x1000_0000_01b3);
    };
    for state in states {
        mix(u64::from(state.surface_id));
        match state.complete_since {
            Some(commit) => {
                mix(1);
                mix(commit.0);
            }
            None => mix(0),
        }
        mix(state.current_commit.0);
        mix(u64::from(state.authoritative));
    }
    signature
}

pub(crate) struct NativeRenderedFrame<'a> {
    pub(crate) pixels: &'a [u32],
    pub(crate) scene_rebuild_kind: DesktopSceneRebuildKind,
    pub(crate) frame_copy_kind: DesktopFrameCopyKind,
}

pub(crate) struct NativeFrameRequest<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) surfaces: &'a [RenderableSurface],
    pub(crate) external_overlay_surface_ids: Vec<u32>,
    pub(crate) special_workspace_dim: SpecialWorkspaceDim,
    pub(crate) visual_state: DesktopVisualState,
    pub(crate) render_generation: u64,
    pub(crate) client_cursor: Option<oblivion_one::compositor::ClientCursorRenderState<'a>>,
}

pub(crate) const fn native_scene_content_generation(render_generation: u64) -> u64 {
    render_generation
}

/// Logs canonical scene evidence failures once per change of reason: a
/// missing promoted scene silently declines every window close animation.
fn log_canonical_scene_capture(failure: Option<&String>) {
    use std::sync::Mutex;
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    let Ok(mut last) = LAST.lock() else {
        return;
    };
    if last.as_ref() == failure {
        return;
    }
    match failure {
        Some(reason) => eprintln!("typhon.canonical_scene event=capture_failed reason={reason}"),
        None => eprintln!("typhon.canonical_scene event=capture_recovered"),
    }
    *last = failure.cloned();
}
