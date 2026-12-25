//! Windows whose size change cross-dissolves through a blur.
//!
//! The geometry track owns the motion. This only remembers which tracks were
//! started with the morph effect, and turns their sampled rectangle into a
//! dissolve progress for the renderer.

use super::*;
use crate::animation_control::{AnimationEffect, AnimationRuntimeCapabilities, AnimationSlot};
use crate::presentation_animation::PresentationRect;
use std::time::Duration;

/// A smaller change reads as a relayout, not as a window changing shape.
const MIN_MORPH_DELTA: f64 = 8.0;
/// Client resizes closer than this belong to one run.
const CLIENT_RESIZE_RUN_GAP: Duration = Duration::from_millis(100);
/// From this many resizes on, the client is animating its own size.
const CLIENT_RESIZE_RUN_LIMIT: u32 = 3;

/// One morphing window in one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResizeMorphSample {
    /// Changes whenever the window starts towards another size.
    pub id: u64,
    pub root_surface_id: u32,
    /// 0 at the old size, 1 at the new one.
    pub progress: f32,
    pub presented_rect: PresentationRect,
    /// Where the window was when it started, in the same space.
    pub source_rect: PresentationRect,
    pub target_size: (f64, f64),
    /// Which point of the window stays in place, per axis: 0 is its left or
    /// top edge, 1 its right or bottom one.
    pub anchor: (f32, f32),
}

#[derive(Debug, Clone, Copy)]
struct ResizeMorph {
    id: u64,
    source: PresentationRect,
    target: PresentationRect,
    /// The track ended, but the client may still owe content of this size.
    settled: bool,
}

#[derive(Debug, Clone, Copy)]
struct ClientResizeRun {
    last: AnimationTime,
    length: u32,
}

#[derive(Debug, Default)]
pub(in crate::compositor) struct ResizeMorphState {
    morphs: HashMap<u32, ResizeMorph>,
    client_runs: HashMap<u32, ClientResizeRun>,
    /// Last configure serial whose size a client has taken up.
    fulfilled_configures: HashMap<u32, u32>,
    last_id: u64,
}

impl ResizeMorphState {
    pub(in crate::compositor) fn forget(&mut self, root_surface_id: u32) {
        self.morphs.remove(&root_surface_id);
        self.client_runs.remove(&root_surface_id);
        self.fulfilled_configures.remove(&root_surface_id);
    }

    /// Counts a client resize and returns how many came in quick succession.
    fn note_client_resize(&mut self, root_surface_id: u32, now: AnimationTime) -> u32 {
        let run = self
            .client_runs
            .entry(root_surface_id)
            .or_insert(ClientResizeRun {
                last: now,
                length: 0,
            });
        let gap = Duration::from_nanos(now.as_nanos().saturating_sub(run.last.as_nanos()));
        run.length = if gap <= CLIENT_RESIZE_RUN_GAP {
            run.length.saturating_add(1)
        } else {
            1
        };
        run.last = now;
        run.length
    }
}

fn rect_distance(a: PresentationRect, b: PresentationRect) -> f64 {
    (a.x() - b.x()).abs()
        + (a.y() - b.y()).abs()
        + (a.width() - b.width()).abs()
        + (a.height() - b.height()).abs()
}

/// The point of one axis that both sizes have at the same place.
fn fixed_point(source: (f64, f64), target: (f64, f64)) -> f32 {
    let grown = target.1 - source.1;
    if grown.abs() < 0.5 {
        return 0.0;
    }
    ((source.0 - target.0) / grown).clamp(0.0, 1.0) as f32
}

fn morph_progress(remaining: f64, total: f64) -> f32 {
    if total <= 0.0 {
        return 1.0;
    }
    (1.0 - remaining / total).clamp(0.0, 1.0) as f32
}

impl CompositorState {
    fn resize_morph_selected(&self, kind: PresentationAnimationKind) -> bool {
        self.animation_control.effective_effect(
            AnimationSlot::from_geometry_kind(kind),
            AnimationRuntimeCapabilities::default(),
        ) == AnimationEffect::GeometryMorph
    }

    /// Called for every geometry animation of a window: starts its morph, or
    /// ends the one a different kind of motion replaces.
    pub(in crate::compositor) fn track_resize_morph(
        &mut self,
        root_surface_id: u32,
        source: PresentationRect,
        target: PresentationRect,
        kind: PresentationAnimationKind,
    ) {
        let resized = (source.width() - target.width()).abs() >= MIN_MORPH_DELTA
            || (source.height() - target.height()).abs() >= MIN_MORPH_DELTA;
        if !resized || !self.resize_morph_selected(kind) {
            self.window_resize_morphs.morphs.remove(&root_surface_id);
            return;
        }
        self.window_resize_morphs.last_id += 1;
        let id = self.window_resize_morphs.last_id;
        self.window_resize_morphs.morphs.insert(
            root_surface_id,
            ResizeMorph {
                id,
                source,
                target,
                settled: false,
            },
        );
    }

    /// Whether this window's content is stretched over its animated box
    /// rather than kept at its natural scale.
    pub(in crate::compositor) fn resize_morph_stretches(&self, root_surface_id: u32) -> bool {
        self.window_resize_morphs
            .morphs
            .contains_key(&root_surface_id)
    }

    /// Ends the morphs whose geometry track settled or was cancelled.
    pub(in crate::compositor) fn prune_resize_morphs(&mut self) {
        if self.window_resize_morphs.morphs.is_empty() || self.layout_batch_depth > 0 {
            return;
        }
        let mut morphs = std::mem::take(&mut self.window_resize_morphs.morphs);
        morphs.retain(|root_surface_id, morph| {
            let tracked = self
                .presentation_scene_node_id_for_root(*root_surface_id)
                .is_some_and(|node| self.presentation_animator.has_geometry_track(node));
            morph.settled |= !tracked;
            tracked
                || self
                    .toplevel_visual_geometries
                    .get(root_surface_id)
                    .is_some_and(|visual| visual.mode_transition)
        });
        self.window_resize_morphs.morphs = morphs;
    }

    pub(in crate::compositor) fn resize_morph_samples(
        &self,
        sample: &PresentationSceneSample,
    ) -> Vec<ResizeMorphSample> {
        if self.window_resize_morphs.morphs.is_empty()
            || self.workspace_overview_on_presenting_output()
        {
            return Vec::new();
        }
        sample
            .transforms
            .iter()
            .filter_map(|transform| {
                let morph = self
                    .window_resize_morphs
                    .morphs
                    .get(&transform.root_surface_id)
                    .filter(|morph| !morph.settled)?;
                // Both rectangles carry the same head offset, so only their
                // difference is comparable with the recorded one.
                let canonical = transform.canonical_rect;
                let remaining = rect_distance(transform.presented_rect, canonical);
                let source_rect = PresentationRect::new(
                    canonical.x() + morph.source.x() - morph.target.x(),
                    canonical.y() + morph.source.y() - morph.target.y(),
                    morph.source.width(),
                    morph.source.height(),
                )?;
                Some(ResizeMorphSample {
                    id: morph.id,
                    root_surface_id: transform.root_surface_id,
                    progress: morph_progress(remaining, rect_distance(morph.source, morph.target)),
                    presented_rect: transform.presented_rect,
                    source_rect,
                    target_size: (morph.target.width(), morph.target.height()),
                    anchor: (
                        fixed_point(
                            (morph.source.x(), morph.source.width()),
                            (morph.target.x(), morph.target.width()),
                        ),
                        fixed_point(
                            (morph.source.y(), morph.source.height()),
                            (morph.target.y(), morph.target.height()),
                        ),
                    ),
                })
            })
            .collect()
    }

    /// Animates a size the client chose by itself, such as a calculator
    /// opening its scientific keypad.
    pub(in crate::compositor) fn animate_client_resize(
        &mut self,
        root_surface_id: u32,
        before: (i32, i32),
        after: (i32, i32),
    ) {
        if before == after
            || !self.resize_morph_selected(PresentationAnimationKind::ProgrammaticResize)
        {
            return;
        }
        if self.client_took_up_a_configure(root_surface_id, after)
            || !self.client_resize_can_animate(root_surface_id)
        {
            return;
        }
        let Some(now) = AnimationTime::monotonic_now() else {
            return;
        };
        let run = self
            .window_resize_morphs
            .note_client_resize(root_surface_id, now);
        if run >= CLIENT_RESIZE_RUN_LIMIT {
            self.window_resize_morphs.morphs.remove(&root_surface_id);
            self.cancel_presentation_geometry_for_root(root_surface_id);
            return;
        }
        let placement = self.surface_placement(root_surface_id);
        let geometry = |(width, height): (i32, i32)| {
            Some(WindowGeometry::new(
                placement,
                u32::try_from(width).ok()?,
                u32::try_from(height).ok()?,
            ))
        };
        if let (Some(previous), Some(target)) = (geometry(before), geometry(after)) {
            self.animate_toplevel_visual_geometry(
                root_surface_id,
                previous,
                target,
                PresentationAnimationKind::ProgrammaticResize,
            );
        }
    }

    /// Whether this size answers a configure the client had not answered yet.
    fn client_took_up_a_configure(&mut self, root_surface_id: u32, size: (i32, i32)) -> bool {
        let configured = self
            .xdg_configure_serials
            .get(&root_surface_id)
            .and_then(|serials| serials.latest_size)
            .is_some_and(|(width, height)| {
                (i64::from(width), i64::from(height)) == (i64::from(size.0), i64::from(size.1))
            });
        let acked = self
            .xdg_surface_lifecycle(root_surface_id)
            .and_then(|lifecycle| lifecycle.last_acked_serial);
        let (true, Some(serial)) = (configured, acked) else {
            return false;
        };
        self.window_resize_morphs
            .fulfilled_configures
            .insert(root_surface_id, serial)
            != Some(serial)
    }

    fn client_resize_can_animate(&self, root_surface_id: u32) -> bool {
        let floating = self
            .window_id_for_surface(root_surface_id)
            .and_then(|window_id| self.window(window_id))
            .is_some_and(|window| {
                window.state.mode() == ToplevelMode::Normal
                    && !window.management.is_some_and(|management| {
                        management.layout() == crate::wm::LayoutMembership::Tiled
                    })
            });
        floating
            && !self
                .toplevel_visual_geometries
                .contains_key(&root_surface_id)
            && !self.window_open_presentation_active(root_surface_id)
            // Nobody saw the old size of a window that is not on screen.
            && self.presented_window_geometry(root_surface_id).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_runs_from_the_old_size_to_the_new_one() {
        assert_eq!(morph_progress(260.0, 260.0), 0.0);
        assert_eq!(morph_progress(130.0, 260.0), 0.5);
        assert_eq!(morph_progress(0.0, 260.0), 1.0);
        assert_eq!(morph_progress(300.0, 260.0), 0.0);
        assert_eq!(morph_progress(0.0, 0.0), 1.0);
    }

    #[test]
    fn content_is_held_by_the_edge_that_stays() {
        assert_eq!(fixed_point((40.0, 340.0), (40.0, 600.0)), 0.0);
        assert_eq!(fixed_point((300.0, 340.0), (40.0, 600.0)), 1.0);
        assert_eq!(fixed_point((170.0, 340.0), (40.0, 600.0)), 0.5);
        assert_eq!(fixed_point((40.0, 340.0), (90.0, 340.0)), 0.0);
    }

    #[test]
    fn a_client_animating_its_own_size_is_recognised() {
        let mut state = ResizeMorphState::default();
        let at = |ms: u64| AnimationTime::from_nanos(1_000_000_000 + ms * 1_000_000);
        assert_eq!(state.note_client_resize(7, at(0)), 1);
        assert_eq!(state.note_client_resize(7, at(16)), 2);
        assert_eq!(state.note_client_resize(7, at(32)), 3);
        assert_eq!(state.note_client_resize(7, at(400)), 1);
    }
}
