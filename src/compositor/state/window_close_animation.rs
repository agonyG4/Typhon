use super::*;
use crate::animation_control::{AnimationEffect, AnimationSlot, scale_curve};
use crate::compositor::PresentedCanonicalSceneSnapshot;
use crate::compositor::state::window_exit_retained::{
    PreparedWindowExit, WindowExitFrozenContent, WindowExitPayload, WindowExitPropertyRevisions,
};
use crate::presentation_animation::{
    AnimationCurve, AnimationTime, EasingCurve, PresentationGeometryMutation, PresentationOpacity,
    PresentationOpacityMutation, PresentationRect, PresentationRetainedVisualIdentity,
    PresentationRetainedVisualKind, PresentationSceneSample, PresentationTransactionMemberKind,
    PresentationTransactionRequest,
};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const WINDOW_CLOSE_BASE_DURATION: Duration = Duration::from_millis(180);
/// The mirror of the open: a shallower shrink than the entrance, since a
/// closing window should leave quickly instead of retreating dramatically.
const WINDOW_CLOSE_SCALE_FACTOR: f64 = 0.9;
/// Hyprland's popin with no percentage shrinks to its 5x5 minimum, centered.
const WINDOW_CLOSE_POPIN_MIN_EXTENT: f64 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct WindowCloseAnimationPlan {
    pub(super) geometry_start: PresentationRect,
    pub(super) geometry_target: PresentationRect,
    pub(super) opacity_start: PresentationOpacity,
    pub(super) opacity_target: PresentationOpacity,
    pub(super) geometry_curve: AnimationCurve,
    pub(super) opacity_curve: AnimationCurve,
}

pub(super) fn window_close_animation_plan(
    effect: AnimationEffect,
    source_presented_rect: PresentationRect,
    source_presented_opacity: PresentationOpacity,
    speed: f64,
    output: Option<PresentationRect>,
) -> Option<WindowCloseAnimationPlan> {
    if !speed.is_finite() || speed <= 0.0 {
        return None;
    }

    let opacity_out =
        |duration, easing| scale_curve(AnimationCurve::easing(duration, easing), speed);
    match effect {
        AnimationEffect::WindowFade => {
            // A retained exit needs a geometry revision; a 1.5% settle is
            // below notice and keeps the fade itself pure.
            let factor = 0.985;
            let width = source_presented_rect.width() * factor;
            let height = source_presented_rect.height() * factor;
            return Some(WindowCloseAnimationPlan {
                geometry_start: source_presented_rect,
                geometry_target: PresentationRect::new(
                    source_presented_rect.x() + (source_presented_rect.width() - width) / 2.0,
                    source_presented_rect.y() + (source_presented_rect.height() - height) / 2.0,
                    width,
                    height,
                )?,
                opacity_start: source_presented_opacity,
                opacity_target: PresentationOpacity::TRANSPARENT,
                geometry_curve: opacity_out(
                    super::window_open_animation::WINDOW_FADE_DURATION,
                    EasingCurve::EaseOutCubic,
                ),
                opacity_curve: opacity_out(
                    super::window_open_animation::WINDOW_FADE_DURATION,
                    EasingCurve::EaseInOutCubic,
                ),
            });
        }
        AnimationEffect::WindowSlide => {
            let duration = super::window_open_animation::WINDOW_SLIDE_CLOSE_DURATION;
            return Some(WindowCloseAnimationPlan {
                geometry_start: source_presented_rect,
                geometry_target: super::window_open_animation::slide_offscreen_rect(
                    source_presented_rect,
                    output,
                )?,
                // Dims on the same ease-in as it accelerates away, so a
                // window near the edge does not pop out at full opacity.
                opacity_start: source_presented_opacity,
                opacity_target: PresentationOpacity::TRANSPARENT,
                geometry_curve: opacity_out(duration, EasingCurve::EaseInCubic),
                opacity_curve: opacity_out(duration, EasingCurve::EaseInCubic),
            });
        }
        AnimationEffect::WindowUnfold => {
            let duration = super::window_open_animation::WINDOW_UNFOLD_DURATION;
            return Some(WindowCloseAnimationPlan {
                geometry_start: source_presented_rect,
                geometry_target: super::window_open_animation::unfold_line_rect(
                    source_presented_rect,
                )?,
                opacity_start: source_presented_opacity,
                opacity_target: PresentationOpacity::TRANSPARENT,
                geometry_curve: opacity_out(duration, EasingCurve::EaseInOutCubic),
                opacity_curve: opacity_out(duration, EasingCurve::EaseInCubic),
            });
        }
        _ => {}
    }
    let geometry_target = match effect {
        AnimationEffect::WindowScale => {
            let width = source_presented_rect.width() * WINDOW_CLOSE_SCALE_FACTOR;
            let height = source_presented_rect.height() * WINDOW_CLOSE_SCALE_FACTOR;
            PresentationRect::new(
                source_presented_rect.x() + (source_presented_rect.width() - width) / 2.0,
                source_presented_rect.y() + (source_presented_rect.height() - height) / 2.0,
                width,
                height,
            )?
        }
        AnimationEffect::WindowGlide => super::window_open_animation::glide_rect(
            source_presented_rect,
            super::window_open_animation::GlideEdge::Bottom,
        )?,
        AnimationEffect::WindowPopin => {
            let width = WINDOW_CLOSE_POPIN_MIN_EXTENT.min(source_presented_rect.width());
            let height = WINDOW_CLOSE_POPIN_MIN_EXTENT.min(source_presented_rect.height());
            PresentationRect::new(
                source_presented_rect.x() + (source_presented_rect.width() - width) / 2.0,
                source_presented_rect.y() + (source_presented_rect.height() - height) / 2.0,
                width,
                height,
            )?
        }
        _ => return None,
    };
    if effect == AnimationEffect::WindowPopin {
        // Geometry (windowsOut) and fade (fadeOut) run on separate curves; the
        // fade finishes well before the shrink, like Hyprland.
        return Some(WindowCloseAnimationPlan {
            geometry_start: source_presented_rect,
            geometry_target,
            opacity_start: source_presented_opacity,
            opacity_target: PresentationOpacity::TRANSPARENT,
            geometry_curve: scale_curve(crate::animation_control::SNAPPY_WINDOWS_OUT_CURVE, speed),
            opacity_curve: scale_curve(crate::animation_control::SNAPPY_FADE_OUT_CURVE, speed),
        });
    }
    let curve = |scale_easing| {
        let (duration, easing) = if effect == AnimationEffect::WindowGlide {
            // KWin's Glide closes on Qt's OutCurve.
            (
                super::window_open_animation::GLIDE_DURATION,
                EasingCurve::QtOutCurve,
            )
        } else {
            (WINDOW_CLOSE_BASE_DURATION, scale_easing)
        };
        scale_curve(AnimationCurve::easing(duration, easing), speed)
    };

    Some(WindowCloseAnimationPlan {
        geometry_start: source_presented_rect,
        geometry_target,
        opacity_start: source_presented_opacity,
        opacity_target: PresentationOpacity::TRANSPARENT,
        // Let the shrink respond immediately while the fade eases in and out.
        // Both finish together, including the group's retained shadow.
        geometry_curve: curve(EasingCurve::EaseOutCubic),
        opacity_curve: curve(EasingCurve::EaseInOutCubic),
    })
}

impl CompositorState {
    /// Freeze one logical toplevel only when the current canonical content is
    /// exactly the content described by the latest promoted physical scene.
    /// DMA-BUF release tokens move into the dedicated prepared store before
    /// canonical teardown starts.
    pub(in crate::compositor) fn prepare_window_exit(&mut self, root_surface_id: u32) -> bool {
        let effect = self.animation_control.effective_effect(
            AnimationSlot::WindowClose,
            self.animation_runtime_capabilities(),
        );
        if !matches!(
            effect,
            AnimationEffect::WindowScale
                | AnimationEffect::WindowGlide
                | AnimationEffect::WindowPopin
                | AnimationEffect::WindowFade
                | AnimationEffect::WindowSlide
                | AnimationEffect::WindowUnfold
        ) {
            return self.decline_window_exit(root_surface_id, "effect_not_animated");
        }

        let Some(window_id) = self.window_id_for_surface(root_surface_id) else {
            return self.decline_window_exit(root_surface_id, "no_window");
        };
        let Some(window) = self.window(window_id) else {
            return self.decline_window_exit(root_surface_id, "window_missing");
        };
        let valid_root_role = match window.backend {
            WindowBackend::Xdg(handle) => {
                handle.root_surface_id() == root_surface_id
                    && self.surface_role(root_surface_id) == SurfaceRole::XdgToplevel
            }
            WindowBackend::X11(_) => self.surface_role(root_surface_id) == SurfaceRole::Xwayland,
        };
        let ineligible = if !valid_root_role {
            Some("invalid_root_role")
        } else if window.root_surface_id != root_surface_id {
            Some("not_window_root")
        } else if !window.is_workspace_managed() {
            Some("not_workspace_managed")
        } else if window.state.is_minimized() {
            Some("minimized")
        } else if !self.window_is_visible_in_active_scene(window_id) {
            Some("not_in_active_scene")
        } else if !self.window_exit_payloads.can_prepare_root(root_surface_id) {
            Some("payload_store_busy")
        } else {
            None
        };
        if let Some(reason) = ineligible {
            if reason == "not_in_active_scene" {
                let owner = self.workspace_owner_window_id(window_id);
                let location = owner
                    .and_then(|owner| self.window(owner))
                    .and_then(|owner| owner.management)
                    .map(|management| management.location());
                let selection = self.active_scene_selection();
                eprintln!(
                    "typhon.window_exit_admission event=scene_detail root_surface_id={root_surface_id} window={window_id:?} owner={owner:?} location={location:?} active_regular={:?} active_special={:?} session_lock_hides={}",
                    selection.regular,
                    selection.special,
                    self.session_lock.hides_content(),
                );
            }
            return self.decline_window_exit(root_surface_id, reason);
        }

        let Some(scene_node_id) = self.scene_node_id_for_window_group(window_id) else {
            return self.decline_window_exit(root_surface_id, "no_scene_node");
        };
        for kind in [
            PresentationRetainedVisualKind::WindowLifecycle,
            PresentationRetainedVisualKind::WindowExit,
        ] {
            if self
                .presentation_animator
                .active_retained_visual(scene_node_id, kind)
                .is_some()
            {
                return self.decline_window_exit(root_surface_id, "retained_visual_active");
            }
        }
        let Some(output_id) = self.native_output_id() else {
            return self.decline_window_exit(root_surface_id, "no_output");
        };
        let Some(promoted) = self.presented_canonical_scene.as_ref() else {
            return self.decline_window_exit(root_surface_id, "no_promoted_scene");
        };
        let Some(physical_geometry) = self.presented_window_geometry(root_surface_id) else {
            return self.decline_window_exit(root_surface_id, "no_presented_geometry");
        };
        if physical_geometry.scene_node_id() != scene_node_id {
            return self.decline_window_exit(root_surface_id, "presented_geometry_node_mismatch");
        }
        let Some(physical_frame) = self.presented_presentation.as_ref() else {
            return self.decline_window_exit(root_surface_id, "no_presented_presentation");
        };
        let physical_opacity = physical_frame.opacity_for_scene_node(scene_node_id);
        let physical_clip = physical_frame.clip_for_scene_node(scene_node_id);

        let (surfaces, scene_nodes, fullscreen_plan, _) =
            self.native_frame_renderable_surfaces_with_scene_nodes_and_composition_plan();
        let owner_roots = surfaces
            .iter()
            .map(|surface| self.presentation_owner_root_for_surface(surface.surface_id))
            .collect::<Vec<_>>();
        if surfaces.len() != scene_nodes.len() || surfaces.len() != owner_roots.len() {
            return self.decline_window_exit(root_surface_id, "surface_alignment");
        }
        let mut current_group_surfaces = Vec::new();
        let mut current_group_nodes = Vec::new();
        for ((surface, scene_node), owner_root) in surfaces
            .iter()
            .zip(scene_nodes.iter().copied())
            .zip(owner_roots.iter().copied())
        {
            if owner_root == root_surface_id {
                current_group_surfaces.push(surface.clone());
                current_group_nodes.push(scene_node);
            }
        }
        if current_group_surfaces.is_empty() {
            return self.decline_window_exit(root_surface_id, "empty_group");
        }

        // Property tracks are cancelled during canonical teardown, after this
        // source has been prepared. Rebuild the effect sample from the latest
        // physical promotion so takeover begins from pixels already shown.
        let mut sample = PresentationSceneSample::empty_for_output(
            physical_frame.output_id,
            physical_frame.sampled_at,
            physical_frame.sample_time_source,
        );
        sample.transforms.clone_from(&physical_frame.transforms);
        sample.opacities.clone_from(&physical_frame.opacities);
        sample.clips.clone_from(&physical_frame.clips);
        let targets = self.native_frame_presentation_targets(surfaces.as_ref());
        let lifecycle = self.lifecycle_scene_sample_at(physical_frame.sampled_at);
        let current_effects = self.resolved_effect_scene_with_presentation_and_lifecycle(
            &sample,
            &fullscreen_plan,
            &lifecycle,
        );
        let current_render_generation = self.scene_render_generation;
        let visual_root_by_surface = crate::compositor::visual_stack_groups(
            surfaces.as_ref(),
            self.active_scene_view.popup_surface_ids(),
        )
        .into_iter()
        .flat_map(|group| {
            group
                .surface_indices()
                .iter()
                .map(|index| (surfaces[*index].surface_id, group.root_surface_id()))
                .collect::<Vec<_>>()
        })
        .collect::<std::collections::HashMap<_, _>>();
        let visual_root_surface_ids = surfaces
            .iter()
            .map(|surface| {
                visual_root_by_surface
                    .get(&surface.surface_id)
                    .copied()
                    .unwrap_or(surface.surface_id)
            })
            .collect::<Vec<_>>();
        let presentation_keys = surfaces
            .iter()
            .map(|surface| self.surface_presentation_key_for_surface(surface.surface_id))
            .collect::<Vec<_>>();
        let Some(current_evidence) = PresentedCanonicalSceneSnapshot::capture(
            output_id,
            current_render_generation,
            current_effects.signature,
            surfaces.as_ref(),
            scene_nodes.as_ref(),
            &owner_roots,
            &presentation_keys,
            &visual_root_surface_ids,
        ) else {
            return self.decline_window_exit(root_surface_id, "evidence_capture_failed");
        };
        if let Some(reason) = super::window_exit_physical::window_exit_source_mismatch(
            Some(promoted),
            output_id,
            root_surface_id,
            current_render_generation,
            current_effects.signature,
            &current_evidence.surfaces,
            true,
        ) {
            return self.decline_window_exit(root_surface_id, reason);
        }

        let canonical_geometry = window
            .x11_geometry
            .as_ref()
            .map(|geometry| geometry.frame)
            .or_else(|| self.current_root_window_geometry(root_surface_id));
        let Some(canonical_rect) = canonical_geometry
            .and_then(|geometry| self.presentation_rect_for_geometry(root_surface_id, geometry))
        else {
            return self.decline_window_exit(root_surface_id, "no_canonical_rect");
        };
        let Some(target) = targets
            .windows()
            .iter()
            .copied()
            .find(|target| target.root_surface_id() == root_surface_id)
        else {
            return self.decline_window_exit(root_surface_id, "no_presentation_target");
        };
        if target.scene_node_id() != scene_node_id || target.canonical_rect() != canonical_rect {
            return self.decline_window_exit(root_surface_id, "target_mismatch");
        }

        let root_position = owner_roots
            .iter()
            .position(|owner_root| *owner_root == root_surface_id)
            .unwrap_or(usize::MAX);
        let (scene_band, layer_rank, stack_position, _) =
            self.renderable_root_stack_key(root_surface_id, root_position);
        let speed = self
            .animation_control
            .configuration()
            .speed_for(AnimationSlot::WindowClose);
        let Some(close_plan) = window_close_animation_plan(
            effect,
            physical_geometry.presented_rect(),
            physical_opacity,
            speed,
            self.window_animation_output_rect(),
        ) else {
            return self.decline_window_exit(root_surface_id, "no_close_plan");
        };
        let current_group_id_set = current_group_surfaces
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<HashSet<_>>();
        let frozen_effects = current_effects
            .instances
            .clone()
            .into_iter()
            .filter(|instance| {
                let surface_id = match instance.anchor {
                    crate::compositor::EffectAnchor::BeforeSurface(surface_id)
                    | crate::compositor::EffectAnchor::ReplaceSurface(surface_id)
                    | crate::compositor::EffectAnchor::AfterSurface(surface_id) => surface_id,
                    crate::compositor::EffectAnchor::OutputPostProcess => return false,
                };
                current_group_id_set.contains(&surface_id)
            })
            .collect::<Vec<_>>();
        let effect_scene = Arc::new(ResolvedEffectScene::new(
            current_effects.generation,
            frozen_effects,
        ));
        let frozen_decoration = self
            .native_decoration_render_instances_for_scale(&current_group_surfaces, 1.0)
            .into_iter()
            .find(|decoration| decoration.root_surface_id() == root_surface_id);

        let evidence_by_surface = current_evidence
            .surfaces_for_owner(root_surface_id)
            .into_iter()
            .map(|evidence| (evidence.key.surface_id, evidence))
            .collect::<std::collections::HashMap<_, _>>();
        let Some(visual_root_surface_ids) = current_group_surfaces
            .iter()
            .map(|surface| evidence_by_surface.get(&surface.surface_id))
            .collect::<Option<Vec<_>>>()
            .map(|evidence| {
                evidence
                    .into_iter()
                    .map(|evidence| evidence.visual_root_surface_id)
                    .collect::<Vec<_>>()
            })
        else {
            return self.decline_window_exit(root_surface_id, "visual_root_evidence_missing");
        };

        let frozen_corner_mask = current_group_surfaces
            .iter()
            .find(|surface| surface.surface_id == root_surface_id)
            .and_then(|root| self.window_corner_mask_for_root(root));
        let content = Arc::new(WindowExitFrozenContent {
            window_id,
            root_surface_id,
            scene_node_id,
            surfaces: current_group_surfaces,
            surface_scene_node_ids: current_group_nodes,
            visual_root_surface_ids,
            presentation_owner_root_surface_ids: vec![root_surface_id; evidence_by_surface.len()],
            canonical_rect,
            committed_window_extent: self
                .current_root_window_geometry(root_surface_id)
                .map(|geometry| (geometry.width, geometry.height)),
            close_geometry_target: close_plan.geometry_target,
            close_curve: close_plan.geometry_curve,
            close_opacity_curve: close_plan.opacity_curve,
            source_presented_rect: physical_geometry.presented_rect(),
            source_presented_opacity: physical_opacity,
            source_presented_clip: physical_clip,
            frozen_decoration,
            frozen_corner_mask,
            effect_scene,
            painter_order: super::window_exit_retained::WindowExitPainterOrder {
                scene_band,
                layer_rank,
                stack_position,
            },
            render_generation: current_render_generation,
            effect_identity_signature: current_effects.signature,
            workspace: self.regular_workspace_for_presentation_owner(root_surface_id),
            special: self.special_workspace_for_presentation_owner(root_surface_id),
        });

        let mut held_release_obligations = Vec::new();
        for surface in &content.surfaces {
            if surface.dmabuf_handle().is_none() {
                continue;
            }
            let Some(obligation) = self.active_dmabuf_buffers.get(&surface.surface_id).cloned()
            else {
                return self.decline_window_exit(root_surface_id, "dmabuf_obligation_missing");
            };
            if obligation.buffer_id != surface.buffer_id()
                || self.buffer_release_is_owned(&obligation)
                || self
                    .active_dmabuf_buffers
                    .has_other_release(&obligation, Some(surface.surface_id))
                || held_release_obligations.iter().any(
                    |held: &super::window_exit_retained::WindowExitReleaseObligation| {
                        held.obligation.same_release_token(&obligation)
                    },
                )
            {
                return self.decline_window_exit(root_surface_id, "dmabuf_obligation_conflict");
            }
            held_release_obligations.push(
                super::window_exit_retained::WindowExitReleaseObligation {
                    surface_id: surface.surface_id,
                    obligation,
                },
            );
        }

        let prepared = PreparedWindowExit {
            content,
            held_release_obligations,
        };
        if self
            .window_exit_payloads
            .prepare_candidate_exact(root_surface_id, prepared)
            .is_err()
        {
            return self.decline_window_exit(root_surface_id, "candidate_rejected");
        }
        let prepared = self
            .window_exit_payloads
            .take_prepared_root(root_surface_id)
            .expect("prepared Window Exit candidate must remain registered");
        for held in prepared.held_release_obligations.clone() {
            let Some(active) = self.active_dmabuf_buffers.remove(&held.surface_id) else {
                self.restore_window_exit_candidate(prepared);
                return self.decline_window_exit(root_surface_id, "dmabuf_obligation_moved");
            };
            if !active.same_release_token(&held.obligation)
                || active.buffer_id != held.obligation.buffer_id
            {
                self.active_dmabuf_buffers.insert(held.surface_id, active);
                self.restore_window_exit_candidate(prepared);
                return self.decline_window_exit(root_surface_id, "dmabuf_obligation_changed");
            }
        }
        match self
            .window_exit_payloads
            .prepare_candidate_exact(root_surface_id, prepared)
        {
            Ok(()) => true,
            Err(prepared) => {
                self.restore_window_exit_candidate(prepared);
                self.decline_window_exit(root_surface_id, "candidate_republish_rejected")
            }
        }
    }

    /// Retain the exact physical frame while a client handles an explicit close.
    pub(in crate::compositor) fn reserve_pending_close(&mut self, root: u32) {
        if self.window_exit_payloads.is_pending_close(root) {
            return;
        }
        let Some(now) = AnimationTime::monotonic_now() else {
            return;
        };
        if self.prepare_window_exit(root) {
            let deadline = now.as_nanos().saturating_add(1_000_000_000);
            if self.window_exit_payloads.mark_pending_close(root, deadline) {
                self.advance_scene_render_generation_for_window_exit();
            } else {
                self.discard_prepared_window_exit(root);
            }
        }
    }

    pub(in crate::compositor) fn cancel_pending_close(&mut self, root: u32) -> bool {
        if !self.window_exit_payloads.is_pending_close(root) {
            return false;
        }
        if self.discard_prepared_window_exit(root) {
            self.advance_scene_render_generation_for_window_exit();
            true
        } else {
            false
        }
    }

    /// Closes are rare, so every declined exit names the guard that refused
    /// admission without adding noise to normal frame output.
    fn decline_window_exit(&self, root_surface_id: u32, reason: &'static str) -> bool {
        eprintln!(
            "typhon.window_exit_admission event=preparation_skipped root_surface_id={root_surface_id} reason={reason}"
        );
        false
    }

    fn restore_window_exit_candidate(&mut self, prepared: PreparedWindowExit) {
        for held in prepared.held_release_obligations {
            let still_current = self
                .current_surface_buffers
                .get(&held.surface_id)
                .is_some_and(|current| current.buffer_id() == held.obligation.buffer_id);
            match self.active_dmabuf_buffers.get(&held.surface_id) {
                Some(active) if active.same_release_use(&held.obligation) => {}
                Some(_) => self.queue_dmabuf_buffer_release(held.obligation),
                None if still_current => {
                    self.active_dmabuf_buffers
                        .insert(held.surface_id, held.obligation);
                }
                None => self.queue_dmabuf_buffer_release(held.obligation),
            }
        }
    }

    pub(in crate::compositor) fn discard_prepared_window_exit(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        let Some(prepared) = self
            .window_exit_payloads
            .take_prepared_root(root_surface_id)
        else {
            return false;
        };
        self.restore_window_exit_candidate(prepared);
        true
    }

    /// Activate a prepared payload only after canonical teardown completed.
    /// Geometry and Opacity commit as one PE transaction; the retained owner
    /// becomes visible only after both exact revisions are recorded.
    pub(in crate::compositor) fn activate_prepared_window_exit(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        let Some(prepared) = self
            .window_exit_payloads
            .take_prepared_root(root_surface_id)
        else {
            return false;
        };
        let scene_node_id = prepared.content.scene_node_id;
        let content = &prepared.content;
        let plan = WindowCloseAnimationPlan {
            geometry_start: content.source_presented_rect,
            geometry_target: content.close_geometry_target,
            opacity_start: content.source_presented_opacity,
            opacity_target: PresentationOpacity::TRANSPARENT,
            geometry_curve: content.close_curve,
            opacity_curve: content.close_opacity_curve,
        };
        let Some(now) = AnimationTime::monotonic_now() else {
            self.restore_window_exit_candidate(prepared);
            return false;
        };
        let identity = match self.presentation_animator.begin_retained_visual(
            scene_node_id,
            PresentationRetainedVisualKind::WindowExit,
            now,
        ) {
            Ok(identity) => identity,
            Err(_) => {
                self.restore_window_exit_candidate(prepared);
                return false;
            }
        };
        let payload = match WindowExitPayload::new(identity, prepared, now) {
            Ok(payload) => payload,
            Err(prepared) => {
                let _ = self
                    .presentation_animator
                    .retire_retained_visual_exact(identity);
                self.restore_window_exit_candidate(prepared);
                return false;
            }
        };
        if let Err(mut payload) = self
            .window_exit_payloads
            .publish_candidate_exact(identity, payload)
        {
            let _ = self
                .presentation_animator
                .retire_retained_visual_exact(identity);
            for held in payload.take_held_release_obligations() {
                self.queue_dmabuf_buffer_release(held.obligation);
            }
            return false;
        }

        let committed = self
            .presentation_animator
            .commit(PresentationTransactionRequest::mixed(
                now,
                vec![PresentationGeometryMutation::new(
                    scene_node_id,
                    plan.geometry_start,
                    plan.geometry_target,
                    plan.geometry_curve,
                )],
                vec![PresentationOpacityMutation::new(
                    scene_node_id,
                    plan.opacity_start,
                    plan.opacity_target,
                    plan.opacity_curve,
                )],
            ));
        let committed = match committed {
            Ok(committed) => committed,
            Err(_) => {
                let _ = self
                    .presentation_animator
                    .retire_retained_visual_exact(identity);
                if let Some(payload) = self.window_exit_payloads.retire_exact(identity) {
                    self.release_retired_window_exit(payload);
                }
                return false;
            }
        };
        let mut geometry_revision_id = None;
        let mut opacity_revision_id = None;
        for member in committed.members() {
            if member.scene_node_id() != scene_node_id || member.transaction_id() != committed.id()
            {
                continue;
            }
            match member.kind() {
                PresentationTransactionMemberKind::Property(
                    crate::presentation_animation::PresentationPropertyKind::Geometry,
                ) => geometry_revision_id = Some(member.revision_id()),
                PresentationTransactionMemberKind::Property(
                    crate::presentation_animation::PresentationPropertyKind::Opacity,
                ) => opacity_revision_id = Some(member.revision_id()),
                _ => {}
            }
        }
        let revisions = geometry_revision_id.zip(opacity_revision_id).map(
            |(geometry_revision_id, opacity_revision_id)| WindowExitPropertyRevisions {
                transaction_id: committed.id(),
                geometry_revision_id,
                opacity_revision_id,
            },
        );
        let Some(revisions) = revisions else {
            self.rollback_window_exit_activation(identity, committed.id(), None);
            return false;
        };
        if !self
            .window_exit_payloads
            .set_property_revisions_before_activation(identity, revisions)
        {
            self.rollback_window_exit_activation(identity, committed.id(), Some(revisions));
            return false;
        }
        match self
            .presentation_animator
            .activate_retained_visual_exact(identity)
        {
            Ok(None) => {}
            Ok(Some(previous)) => {
                let _ = self
                    .presentation_animator
                    .restore_retained_visual_owner_exact(identity, Some(previous));
                self.rollback_window_exit_activation(identity, committed.id(), Some(revisions));
                return false;
            }
            Err(_) => {
                self.rollback_window_exit_activation(identity, committed.id(), Some(revisions));
                return false;
            }
        }
        self.advance_scene_render_generation_for_window_exit();
        true
    }

    fn rollback_window_exit_activation(
        &mut self,
        identity: PresentationRetainedVisualIdentity,
        transaction_id: crate::presentation_animation::PresentationTransactionId,
        revisions: Option<WindowExitPropertyRevisions>,
    ) {
        let cancelled_exact_pair = revisions.is_some_and(|revisions| {
            self.presentation_animator.cancel_property_pair_exact(
                identity.scene_node_id(),
                revisions.transaction_id,
                revisions.geometry_revision_id,
                revisions.opacity_revision_id,
            )
        });
        if !cancelled_exact_pair {
            self.presentation_animator
                .cancel_transaction_exact(identity.scene_node_id(), transaction_id);
        }
        let _ = self
            .presentation_animator
            .retire_active_retained_visual_exact(identity);
        let _ = self
            .presentation_animator
            .retire_retained_visual_exact(identity);
        if let Some(payload) = self.window_exit_payloads.retire_exact(identity) {
            self.release_retired_window_exit(payload);
        }
    }

    pub(in crate::compositor) fn release_retired_window_exit(
        &mut self,
        mut payload: WindowExitPayload,
    ) {
        for held in payload.take_held_release_obligations() {
            self.queue_dmabuf_buffer_release(held.obligation);
        }
    }

    pub(in crate::compositor) fn retire_window_exit_for_root(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        if let Some(prepared) = self
            .window_exit_payloads
            .take_prepared_root(root_surface_id)
        {
            self.restore_window_exit_candidate(prepared);
            return true;
        }
        let Some(identity) = self.window_exit_payloads.identities().find(|identity| {
            self.window_exit_payloads
                .get_exact(*identity)
                .is_some_and(|payload| payload.content.root_surface_id == root_surface_id)
        }) else {
            return false;
        };
        self.retire_window_exit_exact(identity)
    }

    pub(super) fn retire_window_exit_exact(
        &mut self,
        identity: PresentationRetainedVisualIdentity,
    ) -> bool {
        if self
            .presentation_animator
            .active_retained_visual(identity.scene_node_id(), identity.kind())
            != Some(identity)
            || self.window_exit_payloads.get_exact(identity).is_none()
        {
            return false;
        }
        if let Some(revisions) = self
            .window_exit_payloads
            .get_exact(identity)
            .and_then(|payload| payload.property_revisions)
        {
            let cancelled_pair = self.presentation_animator.cancel_property_pair_exact(
                identity.scene_node_id(),
                revisions.transaction_id,
                revisions.geometry_revision_id,
                revisions.opacity_revision_id,
            );
            if !cancelled_pair {
                self.presentation_animator
                    .cancel_transaction_exact(identity.scene_node_id(), revisions.transaction_id);
            }
        }
        if !self
            .presentation_animator
            .retire_active_retained_visual_exact(identity)
        {
            return false;
        }
        let Some(payload) = self.window_exit_payloads.retire_exact(identity) else {
            return false;
        };
        self.release_retired_window_exit(payload);
        self.advance_scene_render_generation_for_window_exit();
        true
    }

    /// Canonical XDG role destruction can follow a null-buffer unmap that
    /// already began Window Exit. `remove_desktop_window` correctly cancels
    /// every property track; rebase that one logical Exit from the latest
    /// physically presented values after the terminal teardown.
    pub(in crate::compositor) fn resume_window_exit_after_canonical_teardown(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        let Some(identity) = self.window_exit_payloads.identities().find(|identity| {
            self.window_exit_payloads
                .get_exact(*identity)
                .is_some_and(|payload| payload.content.root_surface_id == root_surface_id)
        }) else {
            return false;
        };
        if self.presentation_animator.active_retained_visual(
            identity.scene_node_id(),
            PresentationRetainedVisualKind::WindowExit,
        ) != Some(identity)
        {
            return false;
        }
        let Some(now) = AnimationTime::monotonic_now() else {
            return false;
        };
        let Some(mut old_payload) = self.window_exit_payloads.retire_exact(identity) else {
            return false;
        };
        let motion_started_at = old_payload.motion_started_at;
        let content = Arc::make_mut(&mut old_payload.content);
        if let Some(physical_geometry) = self.presented_window_geometry(root_surface_id)
            && physical_geometry.scene_node_id() == content.scene_node_id
        {
            content.source_presented_rect = physical_geometry.presented_rect();
        }
        if let Some(frame) = self.presented_presentation.as_ref() {
            if let Some(opacity) = frame.opacities.iter().find(|opacity| {
                opacity.root_surface_id == root_surface_id
                    && opacity.scene_node_id == content.scene_node_id
            }) {
                content.source_presented_opacity = opacity.opacity;
            }
            if let Some(clip) = frame.clips.iter().find(|clip| {
                clip.root_surface_id == root_surface_id
                    && clip.scene_node_id == content.scene_node_id
            }) {
                content.source_presented_clip = clip.clip;
            }
        }
        let remaining_curve = match content.close_curve {
            AnimationCurve::Easing { duration, curve } => {
                let elapsed_nanos = now.as_nanos().saturating_sub(motion_started_at.as_nanos());
                let remaining_nanos = duration
                    .as_nanos()
                    .saturating_sub(u128::from(elapsed_nanos));
                AnimationCurve::easing(
                    Duration::from_nanos(remaining_nanos.max(1_000_000) as u64),
                    curve,
                )
            }
            AnimationCurve::Spring(spec) => AnimationCurve::spring(spec),
        };
        content.close_curve = remaining_curve;
        let new_content = Arc::new(content.clone());
        let held_release_obligations = old_payload.take_held_release_obligations();
        let _ = self
            .presentation_animator
            .retire_active_retained_visual_exact(identity);
        let _ = self
            .presentation_animator
            .retire_retained_visual_exact(identity);
        let prepared = PreparedWindowExit {
            content: new_content,
            held_release_obligations,
        };
        match self
            .window_exit_payloads
            .prepare_candidate_exact(root_surface_id, prepared)
        {
            Ok(()) => {
                self.advance_scene_render_generation_for_window_exit();
                self.activate_prepared_window_exit(root_surface_id)
            }
            Err(prepared) => {
                for held in prepared.take_release_obligations() {
                    self.queue_dmabuf_buffer_release(held.obligation);
                }
                false
            }
        }
    }

    pub(in crate::compositor) fn advance_scene_render_generation_for_window_exit(&mut self) {
        self.invalidate_frame_visibility();
        self.scene_render_generation = self.scene_render_generation.saturating_add(1);
        self.render_generation = self.render_generation.saturating_add(1);
    }
}
