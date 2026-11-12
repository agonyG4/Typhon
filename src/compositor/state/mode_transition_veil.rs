//! Pre-transition snapshot over maximize/fullscreen animations.
//!
//! A client answers a mode configure with frames still laid out for its old
//! size: kitty's first fullscreen buffer keeps the old cell grid until its
//! resize debounce and the TUI's redraw, Firefox paints its old layout into
//! the new size first. Drawn live, those frames read as an extra
//! intermediate size during the animation. Like macOS, the window instead
//! shows a snapshot of its pre-transition content stretched over the animated
//! box, and the live content cross-fades in once the client had time to
//! settle.
//!
//! The snapshot rides the lifecycle retained-visual machinery: its surfaces
//! (and their dmabuf releases) are pre-captured before the visual geometry
//! moves, the renderer resolves them into one texture, and the squash
//! overlay draws it at the client box the geometry track presents.

use super::lifecycle_precapture::LifecyclePreCapturePreparation;
use crate::compositor::{CompositorState, ResolvedEffectScene, WindowId};
use crate::presentation_animation::{
    AnimationCurve, AnimationTime, PresentationRect, PresentationRetainedVisualKind,
};
use crate::presentation_animation_policy::PresentationAnimationKind;
use crate::window_lifecycle_animation::{
    LifecycleDirection, LifecycleEffectKind, LifecycleVisualGroup,
    MODE_TRANSITION_DEFAULT_DURATION_MS, canonical_visual_rect,
};

/// Everything a mode transition snapshot needs from the window as it looked
/// before its visual geometry moved.
pub(in crate::compositor) struct ModeTransitionVeilSource {
    window_id: WindowId,
    root_surface_id: u32,
    canonical_client_rect: PresentationRect,
    canonical_visual_rect: PresentationRect,
    presented_source_client_rect: PresentationRect,
    effect_scene: ResolvedEffectScene,
    preparation: LifecyclePreCapturePreparation,
}

fn mode_transition_veil_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_MODE_TRANSITION_VEIL").is_none_or(|value| value != "0")
    })
}

fn veil_trace(message: impl FnOnce() -> String) {
    if crate::compositor::fullscreen::fullscreen_trace_enabled() {
        eprintln!("oblivion-one fullscreen: event=mode_veil {}", message());
    }
}

const fn is_mode_transition(kind: PresentationAnimationKind) -> bool {
    matches!(
        kind,
        PresentationAnimationKind::FullscreenEnter
            | PresentationAnimationKind::FullscreenExit
            | PresentationAnimationKind::MaximizeEnter
            | PresentationAnimationKind::MaximizeExit
    )
}

fn curve_duration_nanos(curve: AnimationCurve) -> u64 {
    match curve {
        AnimationCurve::Easing { duration, .. } => {
            u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
        }
        AnimationCurve::Spring(_) => MODE_TRANSITION_DEFAULT_DURATION_MS * 1_000_000,
    }
}

impl CompositorState {
    /// Captures the window's current content for a mode transition of
    /// `kind`. Must run before the transition's visual geometry is installed:
    /// that moves the surfaces' render placement to the target box.
    pub(in crate::compositor) fn prepare_mode_transition_veil(
        &self,
        root_surface_id: u32,
        kind: PresentationAnimationKind,
    ) -> Option<ModeTransitionVeilSource> {
        if !mode_transition_veil_enabled()
            || !is_mode_transition(kind)
            || !self.window_lifecycle_animator.enabled()
            || self.lifecycle_squash_renderer_available != Some(true)
            || self.workspace_presentation.transition().is_some()
            || self.animation_control.curve_for(kind).is_none()
        {
            return None;
        }
        let window_id = self.window_id_for_surface(root_surface_id)?;
        let scene_node_id = self.scene_node_id_for_window_group(window_id)?;
        // A window already in motion is not where its canonical rect says;
        // snapshotting it would jump. Minimize/restore own the slot too.
        if self.presentation_animator.has_geometry_track(scene_node_id)
            || self
                .presentation_animator
                .active_retained_visual(scene_node_id, PresentationRetainedVisualKind::WindowLifecycle)
                .is_some()
        {
            veil_trace(|| format!("root_surface_id={root_surface_id} skipped=window_in_motion"));
            return None;
        }
        // The mode change already moved the surfaces to the target placement;
        // the last presented frame says where the user saw the window.
        let canonical_client_rect = self.lifecycle_window_rect(root_surface_id)?;
        let presented_source_client_rect = self
            .presented_window_geometry(root_surface_id)
            .map(|geometry| geometry.presented_rect())
            .unwrap_or(canonical_client_rect);
        let visible_bounds = self
            .lifecycle_visible_surface_geometry_for_root(root_surface_id, &self.renderable_surfaces)
            .iter()
            .filter_map(|surface| surface.presentation_rect())
            .collect::<Vec<_>>();
        let canonical_visual_rect =
            canonical_visual_rect(canonical_client_rect, visible_bounds, None)?;
        let preparation = match self.capture_lifecycle_precapture_source(window_id, root_surface_id)
        {
            Ok(preparation) => preparation,
            Err(reason) => {
                veil_trace(|| {
                    format!("root_surface_id={root_surface_id} skipped=precapture reason={reason:?}")
                });
                return None;
            }
        };
        let effect_scene = Self::map_effect_scene_to_presentation(
            &self.resolved_effect_scene_for_lifecycle_root(root_surface_id),
            canonical_client_rect,
            presented_source_client_rect,
        );
        Some(ModeTransitionVeilSource {
            window_id,
            root_surface_id,
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
            effect_scene,
            preparation,
        })
    }

    /// Starts the snapshot captured by `prepare_mode_transition_veil` once
    /// the transition's visual geometry is installed.
    pub(in crate::compositor) fn begin_mode_transition_veil(
        &mut self,
        source: ModeTransitionVeilSource,
        kind: PresentationAnimationKind,
    ) {
        let ModeTransitionVeilSource {
            window_id,
            root_surface_id,
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
            effect_scene,
            preparation,
        } = source;
        let Some(curve) = self.animation_control.curve_for(kind) else {
            return;
        };
        let Some(scene_node_id) = self.scene_node_id_for_window_group(window_id) else {
            return;
        };
        let Some(target_client_rect) = self.lifecycle_window_rect(root_surface_id) else {
            return;
        };
        let Some(visual_group) = LifecycleVisualGroup::for_transition(
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
            target_client_rect,
        ) else {
            return;
        };
        let Some(now) = self
            .layout_animation_epoch
            .or_else(AnimationTime::monotonic_now)
        else {
            return;
        };
        let duration_nanos = curve_duration_nanos(curve);
        let admission = self.install_lifecycle_motion_with_preparation(
            scene_node_id,
            window_id,
            root_surface_id,
            Some(presented_source_client_rect),
            Some(canonical_client_rect),
            Some(visual_group),
            LifecycleDirection::Transition,
            LifecycleEffectKind::Crossfade,
            effect_scene,
            None,
            now,
            1.0,
            Some(Ok(preparation)),
            None,
            Some(duration_nanos),
        );
        match admission {
            Ok(_) => veil_trace(|| {
                format!(
                    "root_surface_id={root_surface_id} started kind={kind:?} duration_ms={} source={presented_source_client_rect:?} target={target_client_rect:?}",
                    duration_nanos / 1_000_000
                )
            }),
            Err(failure) => veil_trace(|| {
                format!("root_surface_id={root_surface_id} skipped=admission reason={failure:?}")
            }),
        }
    }

    /// Ends a mode transition snapshot early, e.g. when minimize needs the
    /// window's lifecycle slot.
    pub(in crate::compositor) fn cancel_mode_transition_veil(&mut self, window_id: WindowId) {
        let Some(scene_node_id) = self.scene_node_id_for_window_group(window_id) else {
            return;
        };
        let Some(identity) = self
            .presentation_animator
            .active_retained_visual(scene_node_id, PresentationRetainedVisualKind::WindowLifecycle)
        else {
            return;
        };
        let is_transition = self
            .window_lifecycle_animator
            .sample(identity, AnimationTime::from_nanos(0))
            .is_some_and(|sample| sample.direction == LifecycleDirection::Transition);
        if is_transition {
            self.lifecycle_cancel_window(window_id);
        }
    }

    /// The client box a mode transition snapshot is drawn into this frame:
    /// the geometry track's presented rect, or the settled box once the
    /// track ended.
    pub(in crate::compositor) fn mode_transition_veil_client_rect(
        &self,
        root_surface_id: u32,
        at: AnimationTime,
    ) -> Option<PresentationRect> {
        let scene_node_id = self.presentation_scene_node_id_for_root(root_surface_id)?;
        self.presentation_animator
            .sample_for_scene_node(scene_node_id, at)
            .map(|sample| sample.rect)
            .or_else(|| self.lifecycle_window_rect(root_surface_id))
    }
}
