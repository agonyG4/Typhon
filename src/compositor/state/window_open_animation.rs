use super::*;
use crate::animation_control::{AnimationEffect, AnimationSlot, scale_curve};
use crate::presentation_animation::{
    AnimationCurve, AnimationTime, EasingCurve, PresentationGeometryMutation, PresentationOpacity,
    PresentationOpacityMutation, PresentationPropertyKind, PresentationRect,
    PresentationRetainedVisualKind, PresentationTransactionMember, PresentationTransactionRequest,
};
use std::time::Duration;

/// KWin's Scale starts at 0.8; 0.86 keeps the same sense of the window
/// arriving from depth without the exaggerated bounce of a big jump.
const WINDOW_OPEN_SCALE_FACTOR: f64 = 0.86;
/// The shared desktop step `normal`, on the same curve as the shell's panels.
const WINDOW_OPEN_BASE_DURATION: Duration = Duration::from_millis(240);
/// The fade finishes well before the growth does, so the window is already
/// solid while it eases into place instead of reading as a translucent ghost.
const WINDOW_OPEN_FADE_DURATION: Duration = Duration::from_millis(120);
/// KWin Glide's default duration.
pub(super) const GLIDE_DURATION: Duration = Duration::from_millis(160);
/// KWin Glide's InOpacity: windows start at 40% of their opacity.
const GLIDE_OPEN_OPACITY: f64 = 0.4;

/// Which window edge stays in place while Glide tilts the window away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GlideEdge {
    Top,
    Bottom,
}

/// KWin's Glide in two dimensions. KWin tilts the window 3 degrees about one
/// edge and pushes it 30 units back (z scaled by 0.001) in front of a camera
/// 1.1 away; we keep that projected size, averaged over the tilted height,
/// anchored at the same edge.
pub(super) fn glide_rect(rect: PresentationRect, edge: GlideEdge) -> Option<PresentationRect> {
    const CAMERA_DEPTH: f64 = 1.1;
    const DISTANCE: f64 = 30.0 * 0.001;
    let tilt = 3.0_f64.to_radians();
    let near_scale = CAMERA_DEPTH / (CAMERA_DEPTH + DISTANCE);
    let far_scale = CAMERA_DEPTH / (CAMERA_DEPTH + DISTANCE + rect.height() * tilt.sin() * 0.001);
    let scale = (near_scale + far_scale) / 2.0;
    let width = rect.width() * scale;
    let height = rect.height() * scale * tilt.cos();
    let x = rect.x() + (rect.width() - width) / 2.0;
    let y = match edge {
        GlideEdge::Top => rect.y(),
        GlideEdge::Bottom => rect.y() + rect.height() - height,
    };
    PresentationRect::new(x, y, width, height)
}
/// Hyprland's `popin 80%`: the window grows from 80% of its size, centered.
const WINDOW_OPEN_POPIN_FACTOR: f64 = 0.8;
/// Fade and Unfold run a little longer than Scale: opacity alone carries
/// less motion, so a 180 ms fade reads as a blink.
pub(super) const WINDOW_FADE_DURATION: Duration = Duration::from_millis(240);
pub(super) const WINDOW_UNFOLD_DURATION: Duration = Duration::from_millis(240);
/// Slide travels from off-screen, so its close accelerates away over a
/// short ease-in instead of stopping on screen.
pub(super) const WINDOW_SLIDE_CLOSE_DURATION: Duration = Duration::from_millis(240);

/// Where a window rests just outside the output edge nearest to it, like
/// Hyprland's `slide`. Without an output it drops in from below its height.
pub(super) fn slide_offscreen_rect(
    rect: PresentationRect,
    output: Option<PresentationRect>,
) -> Option<PresentationRect> {
    let Some(output) = output else {
        return PresentationRect::new(
            rect.x(),
            rect.y() + rect.height(),
            rect.width(),
            rect.height(),
        );
    };
    let left = rect.x() - output.x();
    let right = output.x() + output.width() - (rect.x() + rect.width());
    let top = rect.y() - output.y();
    let bottom = output.y() + output.height() - (rect.y() + rect.height());
    let nearest = left.min(right).min(top).min(bottom);
    let (x, y) = if nearest == left {
        (output.x() - rect.width(), rect.y())
    } else if nearest == right {
        (output.x() + output.width(), rect.y())
    } else if nearest == top {
        (rect.x(), output.y() - rect.height())
    } else {
        (rect.x(), output.y() + output.height())
    };
    PresentationRect::new(x, y, rect.width(), rect.height())
}

/// A full-width line through the window's vertical middle, like Hyprland's
/// `gnomed`.
pub(super) fn unfold_line_rect(rect: PresentationRect) -> Option<PresentationRect> {
    const LINE_HEIGHT: f64 = 1.0;
    PresentationRect::new(
        rect.x(),
        rect.y() + (rect.height() - LINE_HEIGHT) / 2.0,
        rect.width(),
        LINE_HEIGHT.min(rect.height()),
    )
}

/// The desktop spring, settled in pixels: a slide from off-screen starts
/// from rest instead of jumping a fifth of the screen in its first frame.
pub(super) fn window_slide_open_curve() -> AnimationCurve {
    AnimationCurve::spring(
        super::workspace_presentation::workspace_spring().with_settlement(0.5, 8.0),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct WindowOpenAnimationPlan {
    pub(super) geometry_start: PresentationRect,
    pub(super) geometry_target: PresentationRect,
    pub(super) geometry_curve: AnimationCurve,
    pub(super) opacity: Option<WindowOpenOpacityAnimationPlan>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct WindowOpenOpacityAnimationPlan {
    pub(super) start: PresentationOpacity,
    pub(super) target: PresentationOpacity,
    pub(super) curve: AnimationCurve,
}

pub(super) fn window_open_animation_plan(
    effect: AnimationEffect,
    target: PresentationRect,
    canonical_opacity: PresentationOpacity,
    speed: f64,
    output: Option<PresentationRect>,
) -> Option<WindowOpenAnimationPlan> {
    match effect {
        AnimationEffect::WindowFade => {
            let curve = scale_curve(
                AnimationCurve::easing(WINDOW_FADE_DURATION, EasingCurve::EaseOutCubic),
                speed,
            );
            return Some(WindowOpenAnimationPlan {
                geometry_start: target,
                geometry_target: target,
                geometry_curve: curve,
                opacity: Some(WindowOpenOpacityAnimationPlan {
                    start: PresentationOpacity::TRANSPARENT,
                    target: canonical_opacity,
                    curve,
                }),
            });
        }
        AnimationEffect::WindowSlide => {
            return Some(WindowOpenAnimationPlan {
                geometry_start: slide_offscreen_rect(target, output)?,
                geometry_target: target,
                geometry_curve: scale_curve(window_slide_open_curve(), speed),
                opacity: None,
            });
        }
        AnimationEffect::WindowUnfold => {
            let curve = |easing| {
                scale_curve(
                    AnimationCurve::easing(WINDOW_UNFOLD_DURATION, easing),
                    speed,
                )
            };
            return Some(WindowOpenAnimationPlan {
                geometry_start: unfold_line_rect(target)?,
                geometry_target: target,
                geometry_curve: curve(EasingCurve::EaseOutCubic),
                opacity: Some(WindowOpenOpacityAnimationPlan {
                    start: PresentationOpacity::TRANSPARENT,
                    target: canonical_opacity,
                    curve: curve(EasingCurve::EaseOutCubic),
                }),
            });
        }
        _ => {}
    }
    let geometry_start = match effect {
        AnimationEffect::WindowScale => {
            let width = target.width() * WINDOW_OPEN_SCALE_FACTOR;
            let height = target.height() * WINDOW_OPEN_SCALE_FACTOR;
            PresentationRect::new(
                target.x() + (target.width() - width) / 2.0,
                target.y() + (target.height() - height) / 2.0,
                width,
                height,
            )?
        }
        AnimationEffect::WindowGlide => glide_rect(target, GlideEdge::Top)?,
        AnimationEffect::WindowPopin => {
            let width = target.width() * WINDOW_OPEN_POPIN_FACTOR;
            let height = target.height() * WINDOW_OPEN_POPIN_FACTOR;
            PresentationRect::new(
                target.x() + (target.width() - width) / 2.0,
                target.y() + (target.height() - height) / 2.0,
                width,
                height,
            )?
        }
        _ => return None,
    };
    if effect == AnimationEffect::WindowPopin {
        // Geometry (windowsIn) and fade (fadeIn) run on separate curves.
        return Some(WindowOpenAnimationPlan {
            geometry_start,
            geometry_target: target,
            geometry_curve: scale_curve(crate::animation_control::SNAPPY_WINDOWS_IN_CURVE, speed),
            opacity: Some(WindowOpenOpacityAnimationPlan {
                start: PresentationOpacity::TRANSPARENT,
                target: canonical_opacity,
                curve: scale_curve(crate::animation_control::SNAPPY_FADE_IN_CURVE, speed),
            }),
        });
    }
    let curve = || {
        scale_curve(
            AnimationCurve::easing(WINDOW_OPEN_BASE_DURATION, EasingCurve::EaseOutCubic),
            speed,
        )
    };

    if effect == AnimationEffect::WindowGlide {
        let curve = scale_curve(
            AnimationCurve::easing(GLIDE_DURATION, EasingCurve::QtInCurve),
            speed,
        );
        return Some(WindowOpenAnimationPlan {
            geometry_start,
            geometry_target: target,
            geometry_curve: curve,
            opacity: Some(WindowOpenOpacityAnimationPlan {
                start: PresentationOpacity::new(canonical_opacity.get() * GLIDE_OPEN_OPACITY)?,
                target: canonical_opacity,
                curve,
            }),
        });
    }
    let opacity = match effect {
        AnimationEffect::WindowScale => Some(WindowOpenOpacityAnimationPlan {
            start: PresentationOpacity::TRANSPARENT,
            target: canonical_opacity,
            curve: scale_curve(
                AnimationCurve::easing(WINDOW_OPEN_FADE_DURATION, EasingCurve::EaseOutCubic),
                speed,
            ),
        }),
        _ => return None,
    };

    Some(WindowOpenAnimationPlan {
        geometry_start,
        geometry_target: target,
        geometry_curve: curve(),
        opacity,
    })
}

impl CompositorState {
    pub(in crate::compositor) fn begin_window_open_animation_after_surface_tree_publication(
        &mut self,
        root_surface_id: u32,
    ) {
        if self.surface_tree_generation.is_some() {
            if !self
                .surface_tree_pending_window_open_animations
                .contains(&root_surface_id)
            {
                self.surface_tree_pending_window_open_animations
                    .push(root_surface_id);
            }
        } else {
            self.maybe_begin_window_open_animation(root_surface_id);
        }
    }

    pub(in crate::compositor) fn window_open_presentation_activity(
        &self,
        root_surface_id: u32,
    ) -> WindowOpenPresentationActivity {
        let Some(ownership) = self
            .window_open_presentation_ownership
            .get(&root_surface_id)
        else {
            return WindowOpenPresentationActivity::default();
        };
        let Some(window_id) = self.window_id_for_surface(root_surface_id) else {
            return WindowOpenPresentationActivity::default();
        };
        if self
            .window(window_id)
            .is_none_or(|window| window.root_surface_id != root_surface_id)
            || self.scene_node_id_for_window_group(window_id) != Some(ownership.scene_node_id)
        {
            return WindowOpenPresentationActivity::default();
        }

        let member_is_exact = |member: Option<PresentationTransactionMember>, property| {
            member.is_some_and(|expected| {
                expected.scene_node_id() == ownership.scene_node_id
                    && expected.property() == Some(property)
                    && self
                        .presentation_animator
                        .active_transaction_member(ownership.scene_node_id, property)
                        == Some(expected)
            })
        };

        WindowOpenPresentationActivity {
            geometry_exact: member_is_exact(ownership.geometry, PresentationPropertyKind::Geometry),
            opacity_exact: member_is_exact(ownership.opacity, PresentationPropertyKind::Opacity),
        }
    }

    pub(in crate::compositor) fn window_open_presentation_active(
        &self,
        root_surface_id: u32,
    ) -> bool {
        self.window_open_presentation_activity(root_surface_id)
            .is_active()
    }

    pub(in crate::compositor) fn suppress_maximize_animation_for_active_window_open(
        &self,
        root_surface_id: u32,
        target_mode: ToplevelMode,
    ) -> bool {
        target_mode == ToplevelMode::Maximized
            && !self
                .animation_control
                .configuration()
                .animate_maximized_window_open
            && self.window_open_presentation_active(root_surface_id)
    }

    pub(in crate::compositor) fn cancel_window_open_presentation_ownership(
        &mut self,
        root_surface_id: u32,
    ) {
        let Some(ownership) = self
            .window_open_presentation_ownership
            .remove(&root_surface_id)
        else {
            return;
        };
        let Some(window_id) = self.window_id_for_surface(root_surface_id) else {
            return;
        };
        if self
            .window(window_id)
            .is_none_or(|window| window.root_surface_id != root_surface_id)
            || self.scene_node_id_for_window_group(window_id) != Some(ownership.scene_node_id)
        {
            return;
        }

        if let Some(member) = ownership.geometry {
            self.presentation_animator
                .cancel_presentation_member_exact(member);
        }
        if let Some(member) = ownership.opacity {
            self.presentation_animator
                .cancel_presentation_member_exact(member);
        }
    }

    pub(in crate::compositor) fn retarget_window_open_after_mode_transition(
        &mut self,
        root_surface_id: u32,
        presentation: ModeTransitionPresentation,
        window_open_was_active: bool,
    ) {
        if presentation != ModeTransitionPresentation::Unpresented
            || !window_open_was_active
            || self
                .window_open_presentation_activity(root_surface_id)
                .geometry_exact
        {
            return;
        }

        // The mode transition took over Geometry. The fade it left behind
        // would collide with the restarted open, so restart both together.
        if let Some(member) = self
            .window_open_presentation_ownership
            .get(&root_surface_id)
            .and_then(|ownership| ownership.opacity)
        {
            self.presentation_animator
                .cancel_presentation_member_exact(member);
        }
        self.begin_window_open_animation_after_surface_tree_publication(root_surface_id);
    }

    pub(in crate::compositor) fn retarget_window_open_after_pending_normal_restore(
        &mut self,
        root_surface_id: u32,
        target_geometry_changed: bool,
    ) {
        if !target_geometry_changed
            || self.mode_transition_presentation(root_surface_id)
                != ModeTransitionPresentation::Unpresented
        {
            return;
        }
        let activity = self.window_open_presentation_activity(root_surface_id);
        if !activity.geometry_exact {
            return;
        }

        // Restart the whole open: the fade is still at its first frame while
        // the window is unpresented, so replacing it alongside the geometry
        // avoids a mixed commit that collides with the surviving fade track.
        let ownership = self
            .window_open_presentation_ownership
            .get(&root_surface_id)
            .copied();
        for member in ownership
            .into_iter()
            .flat_map(|ownership| [ownership.geometry, ownership.opacity])
            .flatten()
        {
            self.presentation_animator
                .cancel_presentation_member_exact(member);
        }
        self.begin_window_open_animation_after_surface_tree_publication(root_surface_id);
    }

    pub(in crate::compositor) fn maybe_begin_window_open_animation(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        let Some(window_id) = self.window_id_for_surface(root_surface_id) else {
            return false;
        };
        let Some(window) = self.window(window_id) else {
            return false;
        };
        if window.root_surface_id != root_surface_id
            || !window.is_workspace_managed()
            || window.state.is_minimized()
            || self.renderable_surface_index(root_surface_id).is_none()
            || !self.window_is_visible_in_active_scene(window_id)
        {
            return false;
        }
        if window.state.mode() == ToplevelMode::Maximized
            && !self
                .animation_control
                .configuration()
                .animate_maximized_window_open
        {
            return false;
        }
        let Some(scene_node_id) = self.scene_node_id_for_window_group(window_id) else {
            return false;
        };
        if self
            .presentation_animator
            .active_retained_visual(
                scene_node_id,
                PresentationRetainedVisualKind::WindowLifecycle,
            )
            .is_some()
        {
            return false;
        }

        let effect = self.animation_control.effective_effect(
            AnimationSlot::WindowOpen,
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
            return false;
        }

        let canonical_opacity = window.canonical_opacity();
        let canonical_geometry = window
            .x11_geometry
            .as_ref()
            .map(|geometry| geometry.frame)
            .or_else(|| self.current_visual_root_window_geometry(root_surface_id))
            .or_else(|| self.current_root_window_geometry(root_surface_id));
        let Some(target) = canonical_geometry
            .and_then(|geometry| self.presentation_rect_for_geometry(root_surface_id, geometry))
        else {
            return false;
        };
        let speed = self
            .animation_control
            .configuration()
            .speed_for(AnimationSlot::WindowOpen);
        let Some(plan) = window_open_animation_plan(
            effect,
            target,
            canonical_opacity,
            speed,
            self.window_animation_output_rect(),
        ) else {
            return false;
        };
        let geometry_is_owned = self.presentation_animator.has_geometry_track(scene_node_id);
        if geometry_is_owned && plan.opacity.is_none() {
            return false;
        }
        let Some(now) = AnimationTime::monotonic_now() else {
            return false;
        };

        let request = match (geometry_is_owned, plan.opacity) {
            (true, Some(opacity)) => PresentationTransactionRequest::opacity(
                now,
                vec![PresentationOpacityMutation::new(
                    scene_node_id,
                    opacity.start,
                    opacity.target,
                    opacity.curve,
                )],
            ),
            (false, Some(opacity)) => PresentationTransactionRequest::mixed(
                now,
                vec![PresentationGeometryMutation::new(
                    scene_node_id,
                    plan.geometry_start,
                    plan.geometry_target,
                    plan.geometry_curve,
                )],
                vec![PresentationOpacityMutation::new(
                    scene_node_id,
                    opacity.start,
                    opacity.target,
                    opacity.curve,
                )],
            ),
            (false, None) => PresentationTransactionRequest::geometry(
                now,
                vec![PresentationGeometryMutation::new(
                    scene_node_id,
                    plan.geometry_start,
                    plan.geometry_target,
                    plan.geometry_curve,
                )],
            ),
            (true, None) => return false,
        };

        let Ok(transaction) = self.presentation_animator.commit(request) else {
            return false;
        };
        let mut ownership = WindowOpenPresentationOwnership {
            scene_node_id,
            geometry: None,
            opacity: None,
        };
        for member in transaction.members().iter().copied() {
            if member.scene_node_id() != scene_node_id {
                continue;
            }
            match member.property() {
                Some(PresentationPropertyKind::Geometry) => ownership.geometry = Some(member),
                Some(PresentationPropertyKind::Opacity) => ownership.opacity = Some(member),
                Some(PresentationPropertyKind::Clip) | None => {}
            }
        }
        if ownership.geometry.is_none() && ownership.opacity.is_none() {
            return false;
        }
        self.window_open_presentation_ownership
            .insert(root_surface_id, ownership);
        true
    }
}

impl CompositorState {
    /// The output rectangle open and close slides travel to and from.
    pub(super) fn window_animation_output_rect(&self) -> Option<PresentationRect> {
        let (width, height) = self.output_dimensions();
        PresentationRect::new(0.0, 0.0, f64::from(width), f64::from(height))
    }
}
