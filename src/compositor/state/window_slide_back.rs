//! KWin's Slide Back: raising a floating window pushes the windows that were
//! covering it out of the way, then lets them settle back underneath.
//!
//! The covering windows are lifted above the raised one while they travel
//! (the same raise marker a maximize/fullscreen transition uses), slide to the
//! nearest free edge, and return once they arrive. They are dropped below the
//! raised window as the return starts, so they glide back behind it.

use super::*;
use crate::presentation_animation::{
    AnimationCurve, AnimationTime, PresentationGeometryMutation, PresentationRect,
    PresentationTransactionRequest, SpringSpec,
};

/// Gap left between the raised window and a window slid clear of it.
const SLIDE_BACK_MARGIN: f64 = 20.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum SlideBackPhase {
    /// Travelling clear of the raised window, lifted above it.
    Out,
    /// Returning to the canonical position, already beneath it.
    Back,
}

/// KWin's `WindowMotionManager` spring. Every 5 ms step it blends velocity as
/// `v = (2.5 v + 0.12 d) / 3.5` and moves by `v`; that discrete system is the
/// critically-near damped spring below (decay 33.6/s, 22.1 rad/s ringing), and
/// it stops within 0.5 px and 0.2 px/step, about 210 ms for a long slide.
fn slide_back_curve() -> AnimationCurve {
    AnimationCurve::spring(SpringSpec::new(1620.52, 67.29).with_settlement(0.5, 40.0))
}

fn rects_intersect(a: PresentationRect, b: PresentationRect) -> bool {
    a.x() < b.x() + b.width()
        && b.x() < a.x() + a.width()
        && a.y() < b.y() + b.height()
        && b.y() < a.y() + a.height()
}

/// The shortest horizontal or vertical shift that moves `over` clear of
/// `under`, KWin's `getSlideDestination`.
fn slide_delta(under: PresentationRect, over: PresentationRect) -> (f64, f64) {
    let left = under.x() - (over.x() + over.width()) - SLIDE_BACK_MARGIN;
    let right = under.x() + under.width() - over.x() + SLIDE_BACK_MARGIN;
    let up = under.y() - (over.y() + over.height()) - SLIDE_BACK_MARGIN;
    let down = under.y() + under.height() - over.y() + SLIDE_BACK_MARGIN;
    let horizontal = if left.abs() > right.abs() {
        right
    } else {
        left
    };
    let vertical = if up.abs() > down.abs() { down } else { up };
    if horizontal.abs() < vertical.abs() {
        (horizontal, 0.0)
    } else {
        (0.0, vertical)
    }
}

struct SlideBackCandidate {
    root_surface_id: u32,
    /// The workspace the window lives in. Slide Back only pairs windows of the
    /// same one: a special workspace floats over the regular windows that stay
    /// visible behind it, and those must not react to a raise inside it.
    location: crate::wm::WorkspaceLocation,
    /// The window box the presentation track animates.
    home: PresentationRect,
    /// The box including server chrome, for overlap tests.
    outer: PresentationRect,
}

impl CompositorState {
    fn slide_back_candidate(&self, window_id: WindowId) -> Option<SlideBackCandidate> {
        let window = self.window(window_id)?;
        let management = window.management?;
        if !window.is_workspace_managed()
            || management.layout() != crate::wm::LayoutMembership::Floating
            || window.state.mode() != ToplevelMode::Normal
            || window.state.is_minimized()
            || window.relationships.parent.is_some()
            || window.relationships.transient_for.is_some()
            || !self.window_is_visible_in_active_scene(window_id)
        {
            return None;
        }
        let root_surface_id = window.root_surface_id;
        let geometry = window
            .x11_geometry
            .as_ref()
            .map(|geometry| geometry.frame)
            .or_else(|| self.current_visual_root_window_geometry(root_surface_id))
            .or_else(|| self.current_root_window_geometry(root_surface_id))?;
        let home = self.presentation_rect_for_geometry(root_surface_id, geometry)?;
        let outer = self.server_decoration_outer_rect(root_surface_id, home);
        Some(SlideBackCandidate {
            root_surface_id,
            location: management.location(),
            home,
            outer,
        })
    }

    /// Called after `raised_id` was brought to the top. `old_stacking` is the
    /// stacking order before the raise.
    pub(in crate::compositor) fn begin_window_slide_back(
        &mut self,
        raised_id: WindowId,
        old_stacking: &[WindowId],
    ) {
        if !self.animation_control.enabled()
            || !self.animation_control.configuration().window_slide_back
        {
            return;
        }
        let Some(raised) = self.slide_back_candidate(raised_id) else {
            return;
        };
        let Some(position) = old_stacking.iter().position(|id| *id == raised_id) else {
            return;
        };
        let raised_owner = self
            .canonical_scene_owner_window_id(raised_id)
            .unwrap_or(raised_id);
        let Some(now) = AnimationTime::monotonic_now() else {
            return;
        };
        let curve = slide_back_curve();

        let mut mutations = Vec::new();
        let mut roots = Vec::new();
        for &covering_id in &old_stacking[position + 1..] {
            if covering_id == raised_id
                || self
                    .canonical_scene_owner_window_id(covering_id)
                    .unwrap_or(covering_id)
                    == raised_owner
            {
                continue;
            }
            let Some(covering) = self.slide_back_candidate(covering_id) else {
                continue;
            };
            if covering.location != raised.location
                || !rects_intersect(raised.outer, covering.outer)
            {
                continue;
            }
            let Some(scene_node_id) =
                self.presentation_scene_node_id_for_root(covering.root_surface_id)
            else {
                continue;
            };
            if self.presentation_animator.has_geometry_track(scene_node_id)
                || self
                    .window_slide_back
                    .contains_key(&covering.root_surface_id)
            {
                continue;
            }
            let (dx, dy) = slide_delta(raised.outer, covering.outer);
            let Some(away) = PresentationRect::new(
                covering.home.x() + dx,
                covering.home.y() + dy,
                covering.home.width(),
                covering.home.height(),
            ) else {
                continue;
            };
            mutations.push(PresentationGeometryMutation::new(
                scene_node_id,
                covering.home,
                away,
                curve,
            ));
            roots.push((covering.root_surface_id, scene_node_id));
        }
        if mutations.is_empty() {
            return;
        }
        if self
            .presentation_animator
            .commit(PresentationTransactionRequest::geometry(now, mutations))
            .is_err()
        {
            return;
        }
        let mut lifted = false;
        for (root_surface_id, scene_node_id) in roots {
            if self.presentation_animator.has_geometry_track(scene_node_id) {
                self.window_slide_back
                    .insert(root_surface_id, SlideBackPhase::Out);
                self.mode_transition_raise_roots.insert(root_surface_id);
                lifted = true;
            }
        }
        if lifted {
            self.restack_for_window_raise_change();
        }
    }

    /// A slide-out track reached its destination: send the window home. The
    /// retarget starts from where the window is, and the raise marker drops so
    /// the window returns beneath the raised one. Returns true when the track
    /// was retargeted instead of being settled.
    pub(in crate::compositor) fn begin_window_slide_back_return(
        &mut self,
        root_surface_id: u32,
        home: PresentationRect,
    ) -> bool {
        if self.window_slide_back.get(&root_surface_id) != Some(&SlideBackPhase::Out) {
            return false;
        }
        let Some(scene_node_id) = self.presentation_scene_node_id_for_root(root_surface_id) else {
            return false;
        };
        let Some(now) = AnimationTime::monotonic_now() else {
            return false;
        };
        let curve = slide_back_curve();
        let committed = self
            .presentation_animator
            .commit(PresentationTransactionRequest::geometry(
                now,
                vec![PresentationGeometryMutation::new(
                    scene_node_id,
                    home,
                    home,
                    curve,
                )],
            ))
            .is_ok();
        if !committed {
            return false;
        }
        self.window_slide_back
            .insert(root_surface_id, SlideBackPhase::Back);
        self.mode_transition_raise_roots.remove(&root_surface_id);
        true
    }

    /// Forgets slide-backs whose track is gone (settled or cancelled).
    /// Returns true when an entry was dropped.
    pub(in crate::compositor) fn prune_window_slide_back(&mut self) -> bool {
        if self.window_slide_back.is_empty() {
            return false;
        }
        let before = self.window_slide_back.len();
        let roots = self.window_slide_back.keys().copied().collect::<Vec<_>>();
        for root_surface_id in roots {
            let live = self
                .presentation_scene_node_id_for_root(root_surface_id)
                .is_some_and(|scene_node_id| {
                    self.presentation_animator.has_geometry_track(scene_node_id)
                });
            if !live {
                self.window_slide_back.remove(&root_surface_id);
            }
        }
        self.window_slide_back.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> PresentationRect {
        PresentationRect::new(x, y, width, height).unwrap()
    }

    #[test]
    fn overlapping_rects_intersect_and_touching_rects_do_not() {
        assert!(rects_intersect(
            rect(0.0, 0.0, 100.0, 100.0),
            rect(50.0, 50.0, 100.0, 100.0)
        ));
        assert!(!rects_intersect(
            rect(0.0, 0.0, 100.0, 100.0),
            rect(100.0, 0.0, 100.0, 100.0)
        ));
    }

    #[test]
    fn slide_takes_the_shortest_way_out_with_a_margin() {
        let under = rect(100.0, 100.0, 400.0, 300.0);
        // Covering the right edge: nearest exit is to the right.
        let over = rect(450.0, 150.0, 200.0, 100.0);
        let (dx, dy) = slide_delta(under, over);
        assert_eq!(dy, 0.0);
        assert_eq!(over.x() + dx, under.x() + under.width() + SLIDE_BACK_MARGIN);
        // Covering the top edge: nearest exit is upwards.
        let over = rect(150.0, 60.0, 100.0, 80.0);
        let (dx, dy) = slide_delta(under, over);
        assert_eq!(dx, 0.0);
        assert_eq!(over.y() + over.height() + dy, under.y() - SLIDE_BACK_MARGIN);
    }

    #[test]
    fn slid_window_no_longer_intersects() {
        let under = rect(0.0, 0.0, 300.0, 300.0);
        let over = rect(100.0, 100.0, 300.0, 300.0);
        let (dx, dy) = slide_delta(under, over);
        let moved = rect(over.x() + dx, over.y() + dy, over.width(), over.height());
        assert!(!rects_intersect(under, moved));
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;

    fn mapped_window(state: &mut CompositorState, root_surface_id: u32) -> WindowId {
        let window_id = state.allocate_window_id().expect("test window ID");
        state
            .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
            .expect("test XDG window");
        let placement = state.surface_placement(root_surface_id);
        state.append_renderable_surface(super::super::desktop_window_tests::x11_shm_surface(
            root_surface_id,
            500,
            400,
            placement,
        ));
        state
            .surface_presentation_generations
            .insert(root_surface_id, 1);
        window_id
    }

    #[test]
    fn raising_a_covered_window_slides_the_cover_out_then_back() {
        let mut state = CompositorState::new(None);
        let below = mapped_window(&mut state, 91);
        let cover = mapped_window(&mut state, 92);
        state.rebuild_active_scene_view();
        state.presentation_animator.set_enabled(true);
        let old_stacking = state.window_stacking.clone();
        assert!(old_stacking.ends_with(&[below, cover]), "{old_stacking:?}");

        assert!(state.raise_window_id(below));
        state.begin_window_slide_back(below, &old_stacking);

        assert_eq!(state.window_slide_back.get(&92), Some(&SlideBackPhase::Out));
        assert!(state.mode_transition_raise_roots.contains(&92));
        let node = state.presentation_scene_node_id_for_root(92).unwrap();
        assert!(state.presentation_animator.has_geometry_track(node));
        // The raised window itself does not move.
        let raised_node = state.presentation_scene_node_id_for_root(91).unwrap();
        assert!(!state.presentation_animator.has_geometry_track(raised_node));

        let home = state
            .presentation_rect_for_geometry(
                92,
                state.current_root_window_geometry(92).expect("geometry"),
            )
            .expect("home rect");
        assert!(state.begin_window_slide_back_return(92, home));
        assert_eq!(
            state.window_slide_back.get(&92),
            Some(&SlideBackPhase::Back)
        );
        assert!(!state.mode_transition_raise_roots.contains(&92));
        // A second return for the same leg is refused.
        assert!(!state.begin_window_slide_back_return(92, home));
    }

    #[test]
    fn windows_of_another_workspace_location_never_slide() {
        let mut state = CompositorState::new(None);
        let below = mapped_window(&mut state, 91);
        let cover = mapped_window(&mut state, 92);
        // The cover lives in a special workspace that floats above the regular
        // one; the regular window stays visible behind it.
        state.window_mut(cover).expect("cover").management = Some(
            crate::wm::WindowManagementState::new(crate::wm::WorkspaceLocation::Special(
                crate::wm::SpecialWorkspaceId::DEFAULT,
            ))
            .with_layout(crate::wm::LayoutMembership::Floating),
        );
        state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);
        state.rebuild_active_scene_view();
        state.presentation_animator.set_enabled(true);
        assert!(state.window_is_visible_in_active_scene(below));
        assert!(state.window_is_visible_in_active_scene(cover));
        let old_stacking = state.window_stacking.clone();
        assert!(old_stacking.ends_with(&[below, cover]), "{old_stacking:?}");

        assert!(state.raise_window_id(below));
        state.begin_window_slide_back(below, &old_stacking);

        assert!(state.window_slide_back.is_empty());
        let node = state.presentation_scene_node_id_for_root(92).unwrap();
        assert!(!state.presentation_animator.has_geometry_track(node));
    }
}
