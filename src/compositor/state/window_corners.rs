//! Rounded-corner masks for ordinary toplevel windows.

use super::window_resize::WindowVisualExtents;
use crate::{
    compositor::{CompositorState, RenderableSurface, window_state::ToplevelMode},
    window_corners::WindowCornerMask,
};

impl CompositorState {
    pub(in crate::compositor) fn set_window_corner_radius(&mut self, radius: f32) -> f32 {
        let radius = crate::window_corners::WindowCornerConfig::sanitize_radius(radius);
        if self.window_corner_radius != radius {
            self.window_corner_radius = radius;
            // Corner masks change coverage even when client geometry and
            // render generation stay unchanged.
            self.invalidate_frame_visibility();
        }
        radius
    }

    /// One mask per normal-mode managed window that has a mapped root surface.
    /// Maximized and fullscreen windows are square and therefore omitted.
    /// Closing windows keep their frozen mask after leaving the desktop model.
    pub(in crate::compositor) fn window_corner_masks(
        &self,
        surfaces: &[RenderableSurface],
    ) -> Vec<WindowCornerMask> {
        let mut masks = Vec::new();
        for window in self.desktop_windows.values() {
            // An active exit owns its original shape and shadow strength even
            // while its live window still exists or focus changes on close.
            if self
                .window_exit_payloads
                .active_payloads()
                .any(|(_, payload)| payload.content.root_surface_id == window.root_surface_id)
            {
                continue;
            }
            let Some(root) = surfaces
                .iter()
                .find(|surface| surface.surface_id == window.root_surface_id)
            else {
                continue;
            };
            if let Some(mask) = self.window_corner_mask_for_root(root) {
                masks.push(mask);
            }
        }
        for (_, payload) in self.window_exit_payloads.active_payloads() {
            if let Some(mask) = payload.content.frozen_corner_mask
                && surfaces
                    .iter()
                    .any(|surface| surface.surface_id == mask.root_surface_id)
            {
                masks.push(mask);
            }
        }
        masks.sort_by_key(|mask| mask.root_surface_id);
        masks
    }

    /// The mask for the window whose root surface is `root`, if it is an
    /// ordinary (normal-mode, managed) window and rounding is enabled.
    pub(in crate::compositor) fn window_corner_mask_for_root(
        &self,
        root: &RenderableSurface,
    ) -> Option<WindowCornerMask> {
        let radius = self.window_corner_radius;
        if radius <= 0.0 {
            return None;
        }
        let window = self
            .desktop_windows
            .get(&self.window_id_for_surface(root.surface_id)?)?;
        if window.root_surface_id != root.surface_id
            || !window.is_workspace_managed()
            || window.state.mode() != ToplevelMode::Normal
        {
            return None;
        }
        let insets = self
            .effective_xdg_window_geometry(root.surface_id)
            .and_then(|effective| {
                let buffer = crate::compositor::BufferSize::new(root.width, root.height)?;
                Some(WindowVisualExtents::from_root_buffer_and_window_geometry(
                    buffer,
                    effective.geometry,
                ))
            })
            .map_or([0.0; 4], |extents| {
                [
                    extents.left as f32,
                    extents.top as f32,
                    extents.right as f32,
                    extents.bottom as f32,
                ]
            });
        if self.client_rounds_own_corners(root) {
            return None;
        }
        Some(WindowCornerMask {
            root_surface_id: root.surface_id,
            radius,
            insets,
            focused: self.focused_root_surface_id() == Some(root.surface_id),
        })
    }

    /// Clients that declare an opaque region with their own rounded corners
    /// (Zen, GTK4, Qt with rounded CSD) are left alone: masking them again
    /// leaves a dark wedge where the two radii disagree.
    fn client_rounds_own_corners(&self, root: &RenderableSurface) -> bool {
        use crate::{
            compositor::blur_assignment::{
                opaque_effect_region, opaque_region_leaves_rounded_corners,
            },
            effects::{EffectRect, EffectRegion},
        };
        let Some(effective) = self.effective_xdg_window_geometry(root.surface_id) else {
            return false;
        };
        let geometry = effective.geometry;
        let (Ok(width), Ok(height)) = (
            u32::try_from(geometry.width),
            u32::try_from(geometry.height),
        ) else {
            return false;
        };
        let Some(rect) = EffectRect::new(geometry.x, geometry.y, width, height) else {
            return false;
        };
        let opaque = opaque_effect_region(&root.opaque_region(), (0, 0));
        opaque_region_leaves_rounded_corners(&EffectRegion::from_rect(rect), &opaque)
    }

    /// Analytic blur coverage that rounds a window's backdrop like its frame.
    pub(in crate::compositor) fn window_corner_coverage(
        &self,
        root: &RenderableSurface,
        origin: (i32, i32),
    ) -> Option<crate::effects::EffectCoverage> {
        let mask = self.window_corner_mask_for_root(root)?;
        let [left, top, right, bottom] = mask.insets.map(f64::from);
        let width = f64::from(root.width) - left - right;
        let height = f64::from(root.height) - top - bottom;
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let client = crate::presentation_animation::PresentationRect::new(
            f64::from(origin.0) + left,
            f64::from(origin.1) + top,
            width,
            height,
        )?;
        // Match the renderer's outer frame: the titlebar owns the upper
        // corners, so the client/titlebar join must not get a second cutout.
        let frame = self.server_decoration_outer_rect(root.surface_id, client);
        Some(crate::effects::EffectCoverage {
            blur_level: 0,
            liquid_glass: 0.0,
            glass_style: Default::default(),
            opacity: 1.0,
            rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                x: frame.x(),
                y: frame.y(),
                width: frame.width(),
                height: frame.height(),
                radius: f64::from(mask.radius)
                    .min(frame.width() / 2.0)
                    .min(frame.height() / 2.0),
            }),
            triangle: None,
        })
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::*;

    #[test]
    fn changing_corner_radius_invalidates_visibility_but_repeating_it_does_not() {
        let mut state = CompositorState::new(None);
        state.window_corner_radius = 0.0;
        let epoch = state.frame_visibility_epoch;
        assert_eq!(state.set_window_corner_radius(12.0), 12.0);
        let changed = state.frame_visibility_epoch;
        assert_ne!(changed, epoch);
        state.set_window_corner_radius(12.0);
        assert_eq!(state.frame_visibility_epoch, changed);
    }
}
