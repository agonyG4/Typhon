use super::*;
use crate::effects::{EffectRect, EffectRegion};
use crate::presentation_animation::{AnimationTime, PresentationClipRect, PresentationSceneSample};
use crate::window_lifecycle_animation::LifecycleSceneSample;
use std::collections::HashMap;

impl CompositorState {
    #[cfg(test)]
    #[allow(dead_code, reason = "Reserved for compositor test helpers")]
    pub(in crate::compositor) fn resolved_effect_scene_for_composition_plan(
        &self,
        fullscreen_plan: &FullscreenCompositionPlan,
    ) -> ResolvedEffectScene {
        let lifecycle = self.lifecycle_scene_sample_at(
            AnimationTime::monotonic_now().unwrap_or(AnimationTime::from_nanos(0)),
        );
        self.resolved_effect_scene_for_composition_plan_with_lifecycle(fullscreen_plan, &lifecycle)
    }

    pub(in crate::compositor) fn resolved_effect_scene_for_composition_plan_with_lifecycle(
        &self,
        fullscreen_plan: &FullscreenCompositionPlan,
        lifecycle: &LifecycleSceneSample,
    ) -> ResolvedEffectScene {
        let scene = self.resolved_effect_scene();
        let instances = scene
            .instances
            .into_iter()
            .filter(|instance| {
                self.effect_instance_allows_presentation(instance, fullscreen_plan, lifecycle)
            })
            .collect();
        ResolvedEffectScene::new(scene.generation, instances)
    }

    pub(in crate::compositor) fn effect_instance_allows_presentation(
        &self,
        instance: &ResolvedEffectInstance,
        fullscreen_plan: &FullscreenCompositionPlan,
        lifecycle: &LifecycleSceneSample,
    ) -> bool {
        let root_surface_id = match instance.anchor {
            EffectAnchor::BeforeSurface(surface_id)
            | EffectAnchor::ReplaceSurface(surface_id)
            | EffectAnchor::AfterSurface(surface_id) => {
                Some(self.root_surface_id_for_surface(surface_id))
            }
            EffectAnchor::OutputPostProcess => None,
        };
        root_surface_id.is_none_or(|root| {
            !lifecycle.restore_suppresses_root(root)
                && fullscreen_plan.allows_composition_root(root)
        })
    }

    pub(in crate::compositor) fn resolved_effect_scene_with_presentation(
        &self,
        presentation: &PresentationSceneSample,
        fullscreen_plan: &FullscreenCompositionPlan,
    ) -> ResolvedEffectScene {
        let lifecycle = self.lifecycle_scene_sample_at(
            AnimationTime::monotonic_now().unwrap_or(AnimationTime::from_nanos(0)),
        );
        self.resolved_effect_scene_with_presentation_and_lifecycle(
            presentation,
            fullscreen_plan,
            &lifecycle,
        )
    }

    pub(in crate::compositor) fn resolved_effect_scene_with_presentation_and_lifecycle(
        &self,
        presentation: &PresentationSceneSample,
        fullscreen_plan: &FullscreenCompositionPlan,
        lifecycle: &LifecycleSceneSample,
    ) -> ResolvedEffectScene {
        let scene = self
            .resolved_effect_scene_for_composition_plan_with_lifecycle(fullscreen_plan, lifecycle);
        let instances = scene
            .instances
            .into_iter()
            .map(|mut instance| {
                let surface_id = match instance.anchor {
                    EffectAnchor::BeforeSurface(surface_id)
                    | EffectAnchor::ReplaceSurface(surface_id)
                    | EffectAnchor::AfterSurface(surface_id) => Some(surface_id),
                    EffectAnchor::OutputPostProcess => None,
                };
                let Some(transform) = surface_id
                    .map(|surface_id| self.root_surface_id_for_surface(surface_id))
                    .and_then(|root| presentation.transform_for_root(root))
                else {
                    return instance;
                };

                self.map_effect_instance_to_presentation(&mut instance, transform);
                instance
            })
            .collect();
        ResolvedEffectScene::new(scene.generation, instances)
    }

    pub(in crate::compositor) fn resolved_effect_scene_with_frame_presentation(
        &self,
        frame_source: &FrameEffectSceneInput<'_>,
        presentation: &PresentationSceneSample,
        fullscreen_plan: &FullscreenCompositionPlan,
        lifecycle: &LifecycleSceneSample,
    ) -> ResolvedEffectScene {
        assert_eq!(
            frame_source.surfaces.len(),
            frame_source.presentation_owner_roots.len(),
            "frame effect owner roots must remain aligned with frame surfaces"
        );
        let owner_root_by_surface = frame_source
            .surfaces
            .iter()
            .zip(frame_source.presentation_owner_roots.iter().copied())
            .map(|(surface, owner_root)| (surface.surface_id, owner_root))
            .collect::<HashMap<_, _>>();
        let scene = self.resolved_effect_scene_for_frame_surfaces(
            frame_source.surfaces,
            frame_source.popup_surface_ids,
        );
        let mut instances = Vec::with_capacity(scene.instances.len());
        for mut instance in scene.instances {
            if !self.effect_instance_allows_presentation(&instance, fullscreen_plan, lifecycle) {
                continue;
            }
            let surface_id = match instance.anchor {
                EffectAnchor::BeforeSurface(surface_id)
                | EffectAnchor::ReplaceSurface(surface_id)
                | EffectAnchor::AfterSurface(surface_id) => Some(surface_id),
                EffectAnchor::OutputPostProcess => None,
            };
            let Some(surface_id) = surface_id else {
                instances.push(instance);
                continue;
            };
            let Some(owner_root) = owner_root_by_surface.get(&surface_id).copied() else {
                instances.push(instance);
                continue;
            };

            if let Some(transform) = presentation.transform_for_root(owner_root) {
                self.map_effect_instance_to_presentation(&mut instance, transform);
            }

            if let Some(workspace_sample) = frame_source.workspace_sample
                && let Some(workspace) = frame_source.workspace_by_owner_root.get(&owner_root)
                && let Some(participant) = workspace_sample
                    .participants
                    .iter()
                    .find(|participant| participant.workspace == *workspace)
            {
                let Some(workspace_clip) = effect_rect_from_logical_clip(
                    participant.logical_cell_clip.x,
                    participant.logical_cell_clip.y,
                    participant.logical_cell_clip.width,
                    participant.logical_cell_clip.height,
                ) else {
                    continue;
                };
                let existing_clip = presentation
                    .clips
                    .iter()
                    .find(|clip| clip.root_surface_id == owner_root)
                    .and_then(|clip| clip.presented_clip);
                let clip = if let Some(existing_clip) = existing_clip {
                    let Some(existing_clip) = effect_rect_from_presentation_clip(existing_clip)
                    else {
                        continue;
                    };
                    let Some(clip) = workspace_clip.intersect(existing_clip) else {
                        continue;
                    };
                    clip
                } else {
                    workspace_clip
                };
                let translation_x = participant.translation_x.round() as i32;
                let translation_y = participant.translation_y.round() as i32;
                instance.region = translate_and_clip_effect_region(
                    &instance.region,
                    translation_x,
                    translation_y,
                    clip,
                );
                let Some(target_bounds) =
                    translate_effect_rect(instance.target_bounds, translation_x, translation_y)
                        .and_then(|bounds| bounds.intersect(clip))
                else {
                    continue;
                };
                instance.target_bounds = target_bounds;
                if let Some(coverage) = instance.coverage.as_ref() {
                    instance.coverage =
                        coverage.translated(f64::from(translation_x), f64::from(translation_y));
                }
                instance.signature = instance.signature.wrapping_mul(0x0000_0100_0000_01b3)
                    ^ workspace_sample.signature
                    ^ participant.workspace_index as u64;
            }

            // A special-workspace slide draws the window moved; its blur
            // stays with it instead of waiting at the resting position.
            if let Some(&(translation_x, translation_y)) = frame_source
                .special_translations_by_owner_root
                .and_then(|translations| translations.get(&owner_root))
            {
                let dx = translation_x.round() as i32;
                let dy = translation_y.round() as i32;
                if (dx, dy) != (0, 0) {
                    translate_effect_instance(&mut instance, dx, dy);
                }
                instance.signature = instance.signature.wrapping_mul(0x0000_0100_0000_01b3)
                    ^ ((dx as u32 as u64) << 32 | dy as u32 as u64);
            }
            instances.push(instance);
        }

        // Full-output and unmapped by window presentation or workspace
        // translation: the special dim it blurs under is full-output too.
        if let Some(blur) = self.special_workspace_blur_instance(
            frame_source.special_workspace_dim,
            frame_source.surfaces,
            frame_source.popup_surface_ids,
            frame_source.output_size,
        ) && self.effect_instance_allows_presentation(&blur, fullscreen_plan, lifecycle)
        {
            instances.push(blur);
        }

        let shared_backdrop_point = instances
            .iter()
            .any(|instance| {
                instance.backdrop_reuse == super::EffectBackdropReuse::PrecomputedShellCandidate
            })
            .then(|| {
                self.shared_backdrop_point(frame_source.surfaces, frame_source.popup_surface_ids)
            })
            .flatten();
        let mut resolved = ResolvedEffectScene::new(scene.generation, instances)
            .with_shared_backdrop_point(shared_backdrop_point);
        if let Some(workspace_sample) = frame_source.workspace_sample {
            resolved.signature =
                resolved.signature.wrapping_mul(0x0000_0100_0000_01b3) ^ workspace_sample.signature;
        }
        resolved
    }

    /// The visual group of the lowest desktop window in `surfaces`: everything
    /// drawn before it (wallpaper and lower layers) forms the shared backdrop
    /// that shell layer blurs may sample instead of the live scene.
    pub(in crate::compositor) fn shared_backdrop_point(
        &self,
        surfaces: &[RenderableSurface],
        popup_surface_ids: &[u32],
    ) -> Option<crate::compositor::effects::SharedBackdropPoint> {
        let window_root = surfaces.iter().find_map(|surface| {
            let root = self.root_surface_id_for_surface(surface.surface_id);
            self.window_id_for_surface(root)
                .is_some_and(|window_id| self.desktop_windows.contains_key(&window_id))
                .then_some(root)
        })?;
        let groups = crate::compositor::render::visual_stack_groups(surfaces, popup_surface_ids);
        let visual_group =
            Self::visual_group_for_surface_in_groups(surfaces, &groups, window_root)?;
        Some(crate::compositor::effects::SharedBackdropPoint {
            anchor: EffectAnchor::BeforeSurface(window_root),
            visual_group,
            scene_order: crate::compositor::effects::EffectSceneOrder {
                group_order: visual_group.get(),
                surface_order: 0,
                phase: 0,
            },
        })
    }
}

fn effect_rect_from_logical_clip(x: f64, y: f64, width: f64, height: f64) -> Option<EffectRect> {
    effect_rect_from_float_bounds(x, y, width, height, true)
}

fn effect_rect_from_presentation_clip(clip: PresentationClipRect) -> Option<EffectRect> {
    effect_rect_from_float_bounds(clip.x(), clip.y(), clip.width(), clip.height(), true)
}

fn effect_rect_from_float_bounds(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    inward: bool,
) -> Option<EffectRect> {
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    let (left, top, right, bottom) = if inward {
        (
            x.ceil(),
            y.ceil(),
            (x + width).floor(),
            (y + height).floor(),
        )
    } else {
        (
            x.floor(),
            y.floor(),
            (x + width).ceil(),
            (y + height).ceil(),
        )
    };
    let left = left.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let top = top.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let right = right.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let bottom = bottom.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    EffectRect::new(
        left,
        top,
        u32::try_from(i64::from(right) - i64::from(left)).ok()?,
        u32::try_from(i64::from(bottom) - i64::from(top)).ok()?,
    )
}

fn translate_effect_rect(rect: EffectRect, dx: i32, dy: i32) -> Option<EffectRect> {
    let left = i64::from(rect.x) + i64::from(dx);
    let top = i64::from(rect.y) + i64::from(dy);
    let right = left + i64::from(rect.width);
    let bottom = top + i64::from(rect.height);
    let left = left.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    let top = top.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    let right = right.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    let bottom = bottom.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    EffectRect::new(
        left as i32,
        top as i32,
        u32::try_from(right - left).ok()?,
        u32::try_from(bottom - top).ok()?,
    )
}

impl CompositorState {
    /// Maps one effect instance through its window's presentation transform.
    ///
    /// A client-side decorated window in a maximize/fullscreen transition is
    /// drawn at natural scale: its content keeps its committed size from the
    /// animated box's top-left, cropped by the box and otherwise uncovered.
    /// Its blur must follow the same placement, or a scaled blur fills the
    /// uncovered part of the box (a blur ghost growing with the box). Every
    /// other presentation stretches content, so the blur is stretched too.
    fn map_effect_instance_to_presentation(
        &self,
        instance: &mut ResolvedEffectInstance,
        transform: crate::presentation_animation::PresentationGroupTransform,
    ) {
        let root = transform.root_surface_id;
        let natural = self.presentation_keeps_natural_scale(root)
            && !self.natural_scale_presentation_edge_extends(root);
        let natural_placement = natural
            .then(|| natural_scale_effect_placement(transform))
            .flatten();
        if let Some((dx, dy, clip)) = natural_placement {
            translate_and_clip_effect_instance(instance, dx, dy, clip);
        } else {
            instance.region = crate::compositor::effects::map_effect_region(
                transform,
                &instance.region,
                instance.target_bounds,
            );
            instance.coverage = crate::compositor::effects::map_effect_coverage(
                transform,
                instance.coverage.as_ref(),
            );
            if let Some(target_bounds) =
                crate::compositor::effects::map_effect_rect(transform, instance.target_bounds)
            {
                instance.target_bounds = target_bounds;
            }
        }
        instance.signature =
            instance.signature.wrapping_mul(0x0000_0100_0000_01b3) ^ transform.signature();
    }
}

/// Moves an effect instance by `(dx, dy)` without scaling it and crops it
/// to `clip`: the blur of content drawn at its committed size inside a box
/// (natural-scale presentation, interactive resize preview).
pub(in crate::compositor) fn translate_and_clip_effect_instance(
    instance: &mut ResolvedEffectInstance,
    dx: i32,
    dy: i32,
    clip: EffectRect,
) {
    instance.region = translate_and_clip_effect_region(&instance.region, dx, dy, clip);
    instance.target_bounds = translate_effect_rect(instance.target_bounds, dx, dy)
        .and_then(|bounds| bounds.intersect(clip))
        .unwrap_or(clip);
    instance.coverage = instance
        .coverage
        .as_ref()
        .and_then(|coverage| coverage.translated(f64::from(dx), f64::from(dy)))
        .and_then(|coverage| clip_effect_coverage(coverage, clip));
}

/// Moves an effect instance by `(dx, dy)` without scaling or clipping it.
fn translate_effect_instance(instance: &mut ResolvedEffectInstance, dx: i32, dy: i32) {
    if !instance.region.rects().is_empty() {
        let mut translated = EffectRegion::empty();
        for rect in instance.region.rects() {
            if let Some(rect) = translate_effect_rect(*rect, dx, dy) {
                translated.push(rect);
            }
        }
        instance.region = translated;
    }
    if let Some(target_bounds) = translate_effect_rect(instance.target_bounds, dx, dy) {
        instance.target_bounds = target_bounds;
    }
    instance.coverage = instance
        .coverage
        .as_ref()
        .and_then(|coverage| coverage.translated(f64::from(dx), f64::from(dy)));
}

/// Translation from the canonical window rect to the animated box, and the
/// box itself, for natural-scale presentation.
fn natural_scale_effect_placement(
    transform: crate::presentation_animation::PresentationGroupTransform,
) -> Option<(i32, i32, EffectRect)> {
    let canonical = transform.canonical_rect;
    let presented = transform.map_rect(canonical)?;
    let dx = (presented.x() - canonical.x()).round();
    let dy = (presented.y() - canonical.y()).round();
    if !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    let left = presented.x().floor();
    let top = presented.y().floor();
    let width = ((presented.x() + presented.width()).ceil() - left).max(1.0);
    let height = ((presented.y() + presented.height()).ceil() - top).max(1.0);
    let clip = EffectRect::new(
        left.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
        top.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
        width.min(f64::from(u32::MAX)) as u32,
        height.min(f64::from(u32::MAX)) as u32,
    )?;
    Some((
        dx.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
        dy.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
        clip,
    ))
}

/// Clips a rounded coverage rectangle to `clip`; the radius shrinks only when
/// the clipped rectangle is smaller than twice the radius.
fn clip_effect_coverage(
    mut coverage: crate::effects::EffectCoverage,
    clip: EffectRect,
) -> Option<crate::effects::EffectCoverage> {
    if let Some(rect) = &mut coverage.rounded_rect {
        let left = rect.x.max(f64::from(clip.x));
        let top = rect.y.max(f64::from(clip.y));
        let right = (rect.x + rect.width).min(f64::from(clip.x) + f64::from(clip.width));
        let bottom = (rect.y + rect.height).min(f64::from(clip.y) + f64::from(clip.height));
        if right <= left || bottom <= top {
            return None;
        }
        rect.x = left;
        rect.y = top;
        rect.width = right - left;
        rect.height = bottom - top;
        rect.radius = rect.radius.min(rect.width / 2.0).min(rect.height / 2.0);
    }
    Some(coverage)
}

fn translate_and_clip_effect_region(
    region: &EffectRegion,
    dx: i32,
    dy: i32,
    clip: EffectRect,
) -> EffectRegion {
    if region.rects().is_empty() && !region.is_empty() {
        return EffectRegion::from_rect(clip);
    }
    let mut translated = EffectRegion::empty();
    for rect in region.rects() {
        if let Some(rect) =
            translate_effect_rect(*rect, dx, dy).and_then(|rect| rect.intersect(clip))
        {
            translated.push(rect);
        }
    }
    translated
}

#[cfg(test)]
mod natural_scale_effect_tests {
    use super::*;
    use crate::presentation_animation::{
        PresentationGroupTransform, PresentationRect, TransitionId,
    };

    fn transform(
        canonical: PresentationRect,
        presented: PresentationRect,
    ) -> PresentationGroupTransform {
        PresentationGroupTransform::new(
            7,
            TransitionId::new(std::num::NonZeroU64::new(5).expect("non-zero")),
            canonical,
            presented,
            false,
        )
    }

    #[test]
    fn natural_scale_blur_translates_to_the_box_without_scaling() {
        // Entering fullscreen: the canonical rect is already the output, the
        // box is still near the old window, and the old 800x600 content is
        // drawn from the box's top-left.
        let transform = transform(
            PresentationRect::new(0.0, 0.0, 1920.0, 1080.0).unwrap(),
            PresentationRect::new(100.0, 50.0, 1200.0, 900.0).unwrap(),
        );
        let (dx, dy, clip) = natural_scale_effect_placement(transform).unwrap();
        assert_eq!((dx, dy), (100, 50));
        assert_eq!(clip, EffectRect::new(100, 50, 1200, 900).unwrap());
        let region = EffectRegion::from_rect(EffectRect::new(0, 0, 800, 600).unwrap());
        let mapped = translate_and_clip_effect_region(&region, dx, dy, clip);
        // The blur stays the content's size instead of filling the box.
        assert_eq!(
            mapped.rects(),
            &[EffectRect::new(100, 50, 800, 600).unwrap()]
        );
    }

    #[test]
    fn rounded_coverage_is_clipped_to_the_box_and_keeps_its_radius() {
        let coverage = crate::effects::EffectCoverage {
            blur_level: 0,
            liquid_glass: 0.0,
            glass_style: Default::default(),
            opacity: 1.0,
            rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                x: 100.0,
                y: 50.0,
                width: 1920.0,
                height: 1080.0,
                radius: 12.0,
            }),
            triangle: None,
        };
        let clipped = clip_effect_coverage(coverage, EffectRect::new(100, 50, 1200, 900).unwrap())
            .and_then(|coverage| coverage.rounded_rect)
            .unwrap();
        assert_eq!(
            (
                clipped.x,
                clipped.y,
                clipped.width,
                clipped.height,
                clipped.radius
            ),
            (100.0, 50.0, 1200.0, 900.0, 12.0)
        );
    }
}
