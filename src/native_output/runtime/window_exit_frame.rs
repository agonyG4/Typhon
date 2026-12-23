use super::*;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use oblivion_one::compositor::{
    DecorationRenderInstance, NativeFramePresentationTargets, PresentationSceneSample,
    PresentationWindowTarget, SceneNodeId, SurfacePresentationKey, WindowExitRenderGroup,
};
use oblivion_one::presentation_animation::AnimationTime;

pub(super) struct WindowExitFrameParts<'a> {
    pub(super) exits: Vec<WindowExitRenderGroup>,
    pub(super) pending: Vec<std::sync::Arc<oblivion_one::compositor::WindowExitFrozenContent>>,
    pub(super) surfaces: Cow<'a, [RenderableSurface]>,
    pub(super) scene_nodes: Cow<'a, [SceneNodeId]>,
    pub(super) owner_roots: Cow<'a, [u32]>,
    pub(super) presented_surfaces: Cow<'a, [RenderableSurface]>,
    pub(super) decorations: Vec<DecorationRenderInstance>,
    pub(super) targets: NativeFramePresentationTargets,
    pub(super) presentation: PresentationSceneSample,
    pub(super) canonical_surface_ids: HashSet<u32>,
    pub(super) canonical_key_by_surface: HashMap<u32, Option<SurfacePresentationKey>>,
}

fn freeze_pending_projection(
    presentation: &mut PresentationSceneSample,
    pending: &[std::sync::Arc<oblivion_one::compositor::WindowExitFrozenContent>],
) -> PresentationSceneSample {
    // The hold is not an animation transaction: do not acknowledge live tracks
    // from pixels rendered using the retained source.
    for content in pending {
        presentation
            .windows
            .retain(|value| value.key != content.root_surface_id);
        presentation
            .transforms
            .retain(|value| value.root_surface_id != content.root_surface_id);
        presentation
            .opacities
            .retain(|value| value.root_surface_id != content.root_surface_id);
        presentation
            .clips
            .retain(|value| value.root_surface_id != content.root_surface_id);
        if !content.source_presented_opacity.is_opaque() {
            presentation.opacities.push(
                oblivion_one::presentation_animation::PresentationGroupOpacity::with_scene_node(
                    content.scene_node_id,
                    content.root_surface_id,
                    content.source_presented_opacity,
                    None,
                ),
            );
        }
    }
    presentation
        .opacities
        .sort_unstable_by_key(|value| value.root_surface_id);
    let mut projection = presentation.clone();
    let synthetic = std::num::NonZeroU64::MAX;
    for content in pending {
        projection.transforms.push(
            oblivion_one::presentation_animation::PresentationGroupTransform::with_scene_node(
                content.scene_node_id,
                content.root_surface_id,
                oblivion_one::presentation_animation::PresentationTransactionId::new(synthetic),
                oblivion_one::presentation_animation::PresentationRevisionId::new(synthetic),
                content.canonical_rect,
                content.source_presented_rect,
                false,
            ),
        );
    }
    projection
        .transforms
        .sort_unstable_by_key(|value| value.root_surface_id);
    for content in pending {
        if !content.source_presented_clip.is_unbounded() {
            let presented_clip = content.source_presented_clip.rect().and_then(|clip| {
                projection
                    .transform_for_root(content.root_surface_id)
                    .and_then(|transform| transform.map_clip_rect(clip))
            });
            presentation.clips.push(
                oblivion_one::presentation_animation::PresentationGroupClip::with_scene_node(
                    content.scene_node_id,
                    content.root_surface_id,
                    content.source_presented_clip,
                    presented_clip,
                    None,
                ),
            );
        }
    }
    presentation
        .clips
        .sort_unstable_by_key(|value| value.root_surface_id);
    projection
}

pub(super) fn resolve_window_exit_frame_parts<'a>(
    server: &OwnCompositorServer,
    canonical_surfaces: &Cow<'a, [RenderableSurface]>,
    canonical_scene_nodes: &Cow<'a, [SceneNodeId]>,
    canonical_owner_roots: &Cow<'a, [u32]>,
    at: AnimationTime,
    sample_time_source: oblivion_one::compositor::PresentationSampleTimeSource,
) -> WindowExitFrameParts<'a> {
    let canonical_presentation_keys = canonical_surfaces
        .iter()
        .map(|surface| server.surface_presentation_key_for_surface(surface.surface_id))
        .collect::<Vec<Option<SurfacePresentationKey>>>();
    let overview = server.workspace_overview_on_presenting_output();
    let exits = if overview {
        Vec::new()
    } else {
        server.active_window_exit_render_groups()
    };
    let pending = server
        .pending_window_close_contents()
        .into_iter()
        .filter(|content| !overview && canonical_owner_roots.contains(&content.root_surface_id))
        .collect::<Vec<_>>();
    let (surfaces, scene_nodes, owner_roots) = server.merge_window_exit_surfaces(
        canonical_surfaces.clone(),
        canonical_scene_nodes.clone(),
        canonical_owner_roots.clone(),
        &exits,
    );
    let mut target_windows = server
        .native_frame_presentation_targets(canonical_surfaces.as_ref())
        .windows()
        .iter()
        .copied()
        .filter(|target| {
            !pending
                .iter()
                .any(|content| content.root_surface_id == target.root_surface_id())
        })
        .collect::<Vec<_>>();
    for content in &pending {
        target_windows.push(
            PresentationWindowTarget::with_scene_node(
                content.scene_node_id,
                content.root_surface_id,
                content.source_presented_rect,
            )
            .with_canonical_opacity(content.source_presented_opacity)
            .with_canonical_clip(content.source_presented_clip),
        );
    }
    for exit in &exits {
        target_windows.push(
            PresentationWindowTarget::with_scene_node(
                exit.content.scene_node_id,
                exit.content.root_surface_id,
                exit.content.canonical_rect,
            )
            // A close always ends invisible; without a live fade track the
            // exit must not fall back to its source opacity (ghost).
            .with_canonical_opacity(
                oblivion_one::presentation_animation::PresentationOpacity::TRANSPARENT,
            )
            .with_canonical_clip(exit.content.source_presented_clip),
        );
    }
    let targets = NativeFramePresentationTargets::from_windows(target_windows);
    let mut presentation = server.presentation_scene_sample_for_targets_at_with_source(
        at,
        sample_time_source,
        &targets,
    );
    server.project_workspace_overview(&mut presentation, &targets, at);
    let projection = freeze_pending_projection(&mut presentation, &pending);
    let mut decorations = server
        .native_decoration_render_instances_for_scale(canonical_surfaces.as_ref(), 1.0)
        .into_iter()
        .filter(|decoration| {
            !pending
                .iter()
                .any(|content| content.root_surface_id == decoration.root_surface_id())
        })
        .map(|decoration| {
            presentation
                .transform_for_root(decoration.root_surface_id())
                .and_then(|transform| {
                    if overview {
                        decoration.with_overview_presentation_transform(transform)
                    } else {
                        decoration.with_presentation_transform(transform)
                    }
                })
                .unwrap_or(decoration)
        })
        .collect::<Vec<_>>();
    for content in &pending {
        if let Some(decoration) = content.frozen_decoration.as_ref() {
            decorations.push(
                projection
                    .transform_for_root(content.root_surface_id)
                    .and_then(|transform| decoration.with_presentation_transform(transform))
                    .unwrap_or_else(|| decoration.clone()),
            );
        }
    }
    for exit in &exits {
        if let Some(decoration) = exit.content.frozen_decoration.as_ref() {
            decorations.push(
                presentation
                    .transform_for_root(exit.content.root_surface_id)
                    .and_then(|transform| decoration.with_presentation_transform(transform))
                    .unwrap_or_else(|| decoration.clone()),
            );
        }
    }
    let mut decoration_order = HashMap::new();
    let mut canonical_decoration_roots = Vec::new();
    for root_surface_id in canonical_owner_roots.iter().copied() {
        if !canonical_decoration_roots.contains(&root_surface_id) {
            canonical_decoration_roots.push(root_surface_id);
        }
    }
    for (stable_order, root_surface_id) in canonical_decoration_roots.iter().copied().enumerate() {
        let (scene_band, layer_rank, stack_position, _) =
            server.native_scene_root_stack_key(root_surface_id, stable_order);
        decoration_order.insert(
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
        decoration_order.insert(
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
    decorations.sort_by_key(|decoration| {
        decoration_order
            .get(&decoration.root_surface_id())
            .copied()
            .unwrap_or((u8::MAX, u8::MAX, u64::MAX, u8::MAX, usize::MAX))
    });
    let presented_surfaces = server.apply_presentation_to_native_frame_surfaces(
        surfaces.clone(),
        owner_roots.as_ref(),
        &projection,
    );
    let pending_roots = pending
        .iter()
        .map(|content| content.root_surface_id)
        .collect::<HashSet<_>>();
    let canonical_surface_ids = canonical_surfaces
        .iter()
        .zip(canonical_owner_roots.iter())
        .filter_map(|(surface, owner)| {
            (!pending_roots.contains(owner)).then_some(surface.surface_id)
        })
        .collect::<HashSet<_>>();
    let canonical_key_by_surface = canonical_surfaces
        .iter()
        .zip(canonical_presentation_keys)
        .map(|(surface, key)| (surface.surface_id, key))
        .collect();

    WindowExitFrameParts {
        exits,
        pending,
        surfaces,
        scene_nodes,
        owner_roots,
        presented_surfaces,
        decorations,
        targets,
        presentation,
        canonical_surface_ids,
        canonical_key_by_surface,
    }
}

#[cfg(test)]
mod pending_tests {
    use super::*;
    use oblivion_one::compositor::{WindowExitFrozenContent, WindowExitPainterOrder};
    use oblivion_one::core::{OutputId, WindowId};
    use oblivion_one::presentation_animation::{
        AnimationCurve, EasingCurve, PresentationClip, PresentationClipRect,
        PresentationGroupOpacity, PresentationGroupTransform, PresentationOpacity,
        PresentationRect, PresentationRevisionId, PresentationSampleTimeSource,
        PresentationTransactionId,
    };
    use std::{num::NonZeroU64, sync::Arc, time::Duration};

    #[test]
    fn pending_close_projects_physical_geometry_opacity_and_clip_without_ack_evidence() {
        let node = SceneNodeId::from_raw(7).unwrap();
        let canonical = PresentationRect::new(10.0, 20.0, 400.0, 300.0).unwrap();
        let physical = PresentationRect::new(30.0, 40.0, 300.0, 200.0).unwrap();
        let opacity = PresentationOpacity::new(0.6).unwrap();
        let clip =
            PresentationClip::Rect(PresentationClipRect::new(10.0, 15.0, 200.0, 100.0).unwrap());
        let curve = AnimationCurve::easing(Duration::from_millis(200), EasingCurve::Linear);
        let content = Arc::new(WindowExitFrozenContent {
            window_id: WindowId::from_raw(1).unwrap(),
            root_surface_id: 4,
            scene_node_id: node,
            surfaces: vec![],
            surface_scene_node_ids: vec![],
            visual_root_surface_ids: vec![],
            presentation_owner_root_surface_ids: vec![],
            canonical_rect: canonical,
            committed_window_extent: None,
            close_geometry_target: physical,
            close_curve: curve,
            close_opacity_curve: curve,
            source_presented_rect: physical,
            source_presented_opacity: opacity,
            source_presented_clip: clip,
            frozen_decoration: None,
            frozen_corner_mask: None,
            effect_scene: Arc::new(Default::default()),
            painter_order: WindowExitPainterOrder {
                scene_band: 0,
                layer_rank: 0,
                stack_position: 0,
            },
            render_generation: 1,
            effect_identity_signature: 1,
            workspace: None,
            special: None,
        });
        let id = NonZeroU64::new(1).unwrap();
        let mut sample = PresentationSceneSample::empty_for_output(
            OutputId::from_raw(1).unwrap(),
            AnimationTime::from_nanos(1),
            PresentationSampleTimeSource::ScheduledTarget,
        );
        sample
            .transforms
            .push(PresentationGroupTransform::with_scene_node(
                node,
                4,
                PresentationTransactionId::new(id),
                PresentationRevisionId::new(id),
                canonical,
                canonical,
                true,
            ));
        sample
            .opacities
            .push(PresentationGroupOpacity::with_scene_node(
                node,
                4,
                PresentationOpacity::OPAQUE,
                None,
            ));
        let projection = freeze_pending_projection(&mut sample, &[content]);
        assert!(sample.transform_for_root(4).is_none());
        assert_eq!(sample.opacity_for_root(4), opacity);
        assert_eq!(sample.clips[0].clip, clip);
        assert!(sample.clips[0].transition.is_none());
        let transform = projection.transform_for_root(4).unwrap();
        assert_eq!(transform.canonical_rect, canonical);
        assert_eq!(transform.presented_rect, physical);
        assert_eq!(
            sample.clips[0].presented_clip,
            clip.rect().and_then(|rect| transform.map_clip_rect(rect))
        );
    }
}
