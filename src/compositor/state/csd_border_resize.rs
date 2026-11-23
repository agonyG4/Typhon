//! Border resize for client-side-decorated windows.
//!
//! Clients that draw their own frame (GTK, Firefox/Zen) use the area around
//! the window geometry for their resize handles. Once a window reports the
//! tiled states they stop offering those handles, so the compositor grabs a
//! thin band around the window geometry itself, like Hyprland's
//! `resize_on_border`. The band is `CSD_BORDER_OUTSIDE_PX` outside and
//! `CSD_BORDER_INSIDE_PX` inside the geometry rectangle, and a grab within
//! `CSD_CORNER_ZONE_PX` of a corner resizes both adjoining edges.

use super::super::decoration::types::DecorationMode;
use super::super::{
    BeginWindowInteraction, ResizeEdges, ToplevelMode, WindowId, WindowInteractionKind,
    WindowInteractionSource,
};
use super::hit_testing::PointerSceneHit;
use super::surface_focus::WindowFocusReason;
use super::*;

const CSD_BORDER_OUTSIDE_PX: f64 = 6.0;
const CSD_BORDER_INSIDE_PX: f64 = 2.0;
const CSD_CORNER_ZONE_PX: f64 = 12.0;
const LEFT_BUTTON: u32 = 0x110;

/// Classifies `point` against the window geometry `rect` (x, y, width, height)
/// and returns the edges a border press on that point should resize, or `None`
/// when the point is not in the grab band.
pub(crate) fn csd_border_resize_edges(
    point: (f64, f64),
    rect: (f64, f64, f64, f64),
) -> Option<ResizeEdges> {
    let (rect_x, rect_y, width, height) = rect;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let x = point.0 - rect_x;
    let y = point.1 - rect_y;
    let inside_band_x = x >= -CSD_BORDER_OUTSIDE_PX && x < width + CSD_BORDER_OUTSIDE_PX;
    let inside_band_y = y >= -CSD_BORDER_OUTSIDE_PX && y < height + CSD_BORDER_OUTSIDE_PX;
    if !inside_band_x || !inside_band_y {
        return None;
    }

    let left_band = x < CSD_BORDER_INSIDE_PX;
    let right_band = x >= width - CSD_BORDER_INSIDE_PX;
    let top_band = y < CSD_BORDER_INSIDE_PX;
    let bottom_band = y >= height - CSD_BORDER_INSIDE_PX;
    let horizontal_edge = left_band || right_band;
    let vertical_edge = top_band || bottom_band;
    if !horizontal_edge && !vertical_edge {
        return None;
    }

    let mut top = top_band;
    let mut bottom = bottom_band;
    let mut left = left_band;
    let mut right = right_band;
    if horizontal_edge {
        if y < CSD_CORNER_ZONE_PX {
            top = true;
        } else if y >= height - CSD_CORNER_ZONE_PX {
            bottom = true;
        }
    }
    if vertical_edge {
        if x < CSD_CORNER_ZONE_PX {
            left = true;
        } else if x >= width - CSD_CORNER_ZONE_PX {
            right = true;
        }
    }
    Some(ResizeEdges::new(top, bottom, left, right))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) struct CsdBorderResizeHit {
    pub(in crate::compositor) window_id: WindowId,
    pub(in crate::compositor) root_surface_id: u32,
    pub(in crate::compositor) edges: ResizeEdges,
}

impl CompositorState {
    /// Finds the client-side-decorated window whose border band contains the
    /// pointer. Windows are scanned topmost first. The scan stops at the
    /// window that owns the topmost client content under the pointer, so a
    /// border never wins over content stacked above it.
    pub(in crate::compositor) fn csd_border_resize_hit_at(
        &mut self,
        x: f64,
        y: f64,
        scene_hit: &PointerSceneHit,
    ) -> Option<CsdBorderResizeHit> {
        let top_root = match scene_hit {
            // The frame of a server-decorated window owns its own resize band.
            PointerSceneHit::Decoration { .. } => return None,
            PointerSceneHit::Client { target } => {
                let surface_id = compositor_surface_id(&target.surface);
                // Popups float above their owner and must keep their input.
                if self.popup_nodes.contains_key(&surface_id) {
                    return None;
                }
                Some(self.presentation_owner_root_for_surface(surface_id))
            }
            PointerSceneHit::None => None,
        };
        let fullscreen_plan = self.fullscreen_composition_plan();
        let roots: Vec<u32> = self
            .visual_stack_groups_cache
            .iter()
            .rev()
            .filter(|group| !group.is_popup())
            .map(|group| group.root_surface_id())
            .collect();
        // Content that is not a window (layer-shell bars, docks, capture
        // overlays) keeps its input even over a window's border band.
        if let Some(top_root) = top_root
            && !roots.contains(&top_root)
        {
            return None;
        }
        for root_surface_id in roots {
            if self.fullscreen_plan_allows_interaction_root(&fullscreen_plan, root_surface_id)
                && !self.lifecycle_root_restore_suppressed(root_surface_id)
                && let Some(hit) = self.csd_border_resize_hit_for_root(root_surface_id, x, y)
            {
                return Some(hit);
            }
            if top_root == Some(root_surface_id) {
                break;
            }
        }
        None
    }

    /// Shape of the compositor-drawn resize cursor: an active interaction wins
    /// over a border hover, and a hover wins over the client's own cursor.
    pub(in crate::compositor) fn compositor_cursor_override_shape(
        &self,
    ) -> Option<InteractionCursorShape> {
        self.interaction_cursor_override
            .map(|override_state| override_state.shape)
            .or(self.border_resize_hover_cursor)
    }

    /// Tracks the resize cursor for a pointer resting on a client-decorated
    /// border band. Hover is only shown while no interaction, pointer grab,
    /// pointer constraint or button is active, so a drag or lock keeps its own cursor.
    pub(in crate::compositor) fn update_border_resize_hover_for_scene_hit(
        &mut self,
        hit: &PointerSceneHit,
    ) {
        let idle = self.window_interaction.is_none()
            && self.interaction_cursor_override.is_none()
            && self.held_pointer_buttons.is_empty()
            && self.active_locked_pointer_binding().is_none()
            && self.active_confined_pointer_binding().is_none()
            && !self.has_pending_locked_pointer_reveal();
        let next = if idle {
            let (x, y) = (self.last_pointer_x, self.last_pointer_y);
            self.csd_border_resize_hit_at(x, y, hit).map(|border| {
                InteractionCursorShape::for_window_interaction(WindowInteractionKind::Resize(
                    border.edges,
                ))
            })
        } else {
            None
        };
        if next == self.border_resize_hover_cursor {
            return;
        }
        self.border_resize_hover_cursor = next;
        self.advance_render_generation(RenderGenerationCause::CursorState);
        self.sync_cursor_visibility_request();
    }

    fn csd_border_resize_hit_for_root(
        &mut self,
        root_surface_id: u32,
        x: f64,
        y: f64,
    ) -> Option<CsdBorderResizeHit> {
        let window_id = self.window_id_for_surface(root_surface_id)?;
        let window = self.window(window_id)?;
        if window.state.mode() != ToplevelMode::Normal
            || window.management.is_none()
            || !window.is_normal_x11_role()
        {
            return None;
        }
        if self.effective_window_decoration_mode_for_surface(root_surface_id, ToplevelMode::Normal)
            == DecorationMode::ServerSide
        {
            return None;
        }
        let (local_x, local_y, width, height) =
            self.root_window_local_point_at(root_surface_id, x, y)?;
        let edges = csd_border_resize_edges(
            (local_x, local_y),
            (0.0, 0.0, f64::from(width), f64::from(height)),
        )?;
        Some(CsdBorderResizeHit {
            window_id,
            root_surface_id,
            edges,
        })
    }

    /// Starts a compositor resize when a left press lands in the border band
    /// of a client-side-decorated window. Returns `true` when the press is
    /// consumed, so the client never sees it.
    pub(in crate::compositor) fn begin_csd_border_resize_for_press(
        &mut self,
        button: u32,
        scene_hit: &PointerSceneHit,
    ) -> bool {
        if button != LEFT_BUTTON {
            return false;
        }
        let x = self.last_pointer_x;
        let y = self.last_pointer_y;
        let Some(hit) = self.csd_border_resize_hit_at(x, y, scene_hit) else {
            return false;
        };
        let _ = self.activate_desktop_window(hit.window_id, WindowFocusReason::PointerPress);
        self.begin_window_interaction_for_root(BeginWindowInteraction {
            window_id: Some(hit.window_id),
            root_surface_id: hit.root_surface_id,
            x,
            y,
            kind: WindowInteractionKind::Resize(hit.edges),
            source: WindowInteractionSource::NativeBinding,
            trigger_button: Some(button),
            trigger_serial: None,
            pointer_motion_surface_id: None,
            decoration_owned: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::hit_testing::PointerSceneHit;
    use super::csd_border_resize_edges;
    use crate::compositor::interaction::{InteractionCursorOverride, InteractionCursorShape};
    use crate::compositor::{CompositorState, ResizeEdges};

    #[test]
    fn border_hover_cursor_yields_to_interaction_and_shows_when_idle() {
        let mut state = CompositorState {
            border_resize_hover_cursor: Some(InteractionCursorShape::ResizeHorizontal),
            ..Default::default()
        };
        assert_eq!(
            state.compositor_cursor_override_shape(),
            Some(InteractionCursorShape::ResizeHorizontal)
        );
        assert!(state.interaction_cursor_override_active());
        assert_eq!(
            state.compositor_cursor_shape(),
            crate::cursor_theme::CompositorCursorShape::ResizeHorizontal
        );

        state.interaction_cursor_override = Some(InteractionCursorOverride {
            shape: InteractionCursorShape::Move,
        });
        assert_eq!(
            state.compositor_cursor_override_shape(),
            Some(InteractionCursorShape::Move)
        );
    }

    #[test]
    fn border_hover_is_cleared_without_a_border_under_the_pointer() {
        let mut state = CompositorState {
            border_resize_hover_cursor: Some(InteractionCursorShape::ResizeVertical),
            ..Default::default()
        };
        state.update_border_resize_hover_for_scene_hit(&PointerSceneHit::None);
        assert_eq!(state.border_resize_hover_cursor, None);
        assert!(!state.interaction_cursor_override_active());
    }

    const RECT: (f64, f64, f64, f64) = (0.0, 0.0, 300.0, 200.0);

    fn edges(x: f64, y: f64) -> Option<ResizeEdges> {
        csd_border_resize_edges((x, y), RECT)
    }

    fn assert_edges(actual: Option<ResizeEdges>, top: bool, bottom: bool, left: bool, right: bool) {
        assert_eq!(actual, Some(ResizeEdges::new(top, bottom, left, right)));
    }

    #[test]
    fn content_center_is_not_a_border() {
        assert_eq!(edges(150.0, 100.0), None);
    }

    #[test]
    fn band_is_six_px_outside_and_two_px_inside() {
        assert_edges(edges(-6.0, 100.0), false, false, true, false);
        assert_eq!(edges(-6.5, 100.0), None);
        assert_edges(edges(1.0, 100.0), false, false, true, false);
        assert_eq!(edges(2.0, 100.0), None);
        assert_edges(edges(305.0, 100.0), false, false, false, true);
        assert_eq!(edges(306.5, 100.0), None);
        assert_edges(edges(298.0, 100.0), false, false, false, true);
        assert_eq!(edges(297.9, 100.0), None);
    }

    #[test]
    fn top_and_bottom_bands_use_the_same_widths() {
        assert_edges(edges(150.0, -6.0), true, false, false, false);
        assert_eq!(edges(150.0, -7.0), None);
        assert_edges(edges(150.0, 1.0), true, false, false, false);
        assert_eq!(edges(150.0, 2.0), None);
        assert_edges(edges(150.0, 205.0), false, true, false, false);
        assert_eq!(edges(150.0, 206.5), None);
        assert_edges(edges(150.0, 198.0), false, true, false, false);
    }

    #[test]
    fn corners_within_twelve_px_resize_both_edges() {
        assert_edges(edges(-2.0, -2.0), true, false, true, false);
        assert_edges(edges(302.0, 202.0), false, true, false, true);
        assert_edges(edges(-2.0, 202.0), false, true, true, false);
        assert_edges(edges(302.0, -2.0), true, false, false, true);
    }

    #[test]
    fn side_band_near_a_corner_also_grabs_the_adjoining_edge() {
        assert_edges(edges(-2.0, 8.0), true, false, true, false);
        assert_edges(edges(-2.0, 100.0), false, false, true, false);
        assert_edges(edges(150.0, -3.0), true, false, false, false);
        assert_edges(edges(5.0, -3.0), true, false, true, false);
        assert_edges(edges(20.0, -3.0), true, false, false, false);
        assert_edges(edges(295.0, 203.0), false, true, false, true);
        assert_edges(edges(250.0, 203.0), false, true, false, false);
    }

    #[test]
    fn rect_origin_offsets_the_point() {
        let rect = (100.0, 50.0, 300.0, 200.0);
        assert_eq!(
            csd_border_resize_edges((99.0, 100.0), rect),
            Some(ResizeEdges::new(false, false, true, false))
        );
        assert_eq!(csd_border_resize_edges((50.0, 100.0), rect), None);
    }

    #[test]
    fn degenerate_rect_has_no_border() {
        assert_eq!(
            csd_border_resize_edges((0.0, 0.0), (0.0, 0.0, 0.0, 10.0)),
            None
        );
        assert_eq!(
            csd_border_resize_edges((0.0, 0.0), (0.0, 0.0, 10.0, -1.0)),
            None
        );
    }
}
