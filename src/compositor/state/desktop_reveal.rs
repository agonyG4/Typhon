//! Show Desktop and click-wallpaper-to-reveal-desktop, after macOS: a left
//! click on the bare desktop (when enabled) or Super+D pushes every window of
//! the active workspace radially away from the screen centre until only a
//! sliver of it shows at an edge or corner. Clicking the desktop again,
//! Super+D, focusing or opening any window, or switching workspaces brings
//! them back. A click counts on release and only without a drag, so selecting
//! icons with a rubber band leaves the windows where they are.
//!
//! Eclipse's desktop edit mode holds the desktop revealed while its overlay is
//! mapped and takes the keyboard. A closing overlay gives the keyboard up, so
//! the windows come back while it is still fading out. No protocol is needed
//! and a crashed shell cannot leave the windows away.
//!
//! Windows really move (compositor placement, no client resize), so hit
//! testing, damage, blur and screencast see the same thing the user does.

use super::*;
use crate::compositor::layer_shell::{KeyboardInteractivity, Layer};
use crate::presentation_animation_policy::PresentationAnimationKind;

/// Layer-shell namespace of Eclipse's full-output desktop input surface.
const DESKTOP_INTERACTION_NAMESPACE: &str = "astrea-desktop-interaction";
/// Layer-shell namespace of Eclipse's desktop edit mode overlay.
const EDIT_MODE_NAMESPACE: &str = "astrea-edit-mode";
/// Logical pixels of each window left on screen while the desktop shows.
const SLIVER_MIN_PX: f64 = 32.0;
const SLIVER_MAX_PX: f64 = 72.0;
const SLIVER_OUTPUT_FRACTION: f64 = 0.03;
/// Normalised distance from the output centre under which a window counts as
/// centred and slides straight to the side its centre leans toward.
const CENTRED_WINDOW_RADIUS: f64 = 0.08;
/// Logical pixels the pointer may stray during a click, as in Qt, so the shell
/// starts its rubber band exactly when the press stops being a click.
const CLICK_SLOP_PX: f64 = 10.0;
/// evdev BTN_LEFT.
const BTN_LEFT: u32 = 0x110;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RevealedWindow {
    window_id: WindowId,
    original: SurfacePlacement,
    revealed: SurfacePlacement,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor) struct DesktopReveal {
    location: WorkspaceLocation,
    windows: Vec<RevealedWindow>,
    /// Begun for the edit mode overlay, so it ends with it.
    for_edit_mode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::compositor) struct DesktopPress {
    x: f64,
    y: f64,
    /// Whether the desktop was revealed when the button went down. Something
    /// else may bring the windows back before it goes up.
    revealed: bool,
}

impl CompositorState {
    /// True when `root_surface_id` is the bare desktop: the wallpaper or
    /// Eclipse's desktop input surface.
    fn is_desktop_surface(&self, root_surface_id: u32) -> bool {
        self.layer_surfaces
            .get(&root_surface_id)
            .is_some_and(|role| {
                role.committed.layer == Layer::Background
                    || (role.committed.layer == Layer::Bottom
                        && role.namespace == DESKTOP_INTERACTION_NAMESPACE)
            })
    }

    /// Notes a pointer press before it is delivered. `root_surface_id` is the
    /// presentation owner root under the pointer, `None` for no surface. The
    /// press is always delivered afterwards.
    pub(in crate::compositor) fn desktop_reveal_on_pointer_press(
        &mut self,
        button: u32,
        root_surface_id: Option<u32>,
    ) {
        if button != BTN_LEFT
            || !self.held_pointer_buttons.is_empty()
            || !self
                .animation_control
                .configuration()
                .click_wallpaper_reveals_desktop
        {
            return;
        }
        let on_desktop = root_surface_id.is_none_or(|root| self.is_desktop_surface(root));
        if on_desktop {
            self.desktop_press = Some(DesktopPress {
                x: self.last_pointer_x,
                y: self.last_pointer_y,
                revealed: self.desktop_reveal.is_some(),
            });
        }
    }

    /// Drops a pending desktop click once the pointer has gone too far.
    pub(in crate::compositor) fn desktop_reveal_on_pointer_motion(&mut self) {
        if self.desktop_press.is_some_and(|press| {
            (self.last_pointer_x - press.x).hypot(self.last_pointer_y - press.y) >= CLICK_SLOP_PX
        }) {
            self.desktop_press = None;
        }
    }

    /// Completes a desktop click: reveals the desktop, or brings the windows
    /// back.
    pub(in crate::compositor) fn desktop_reveal_on_pointer_release(&mut self, button: u32) {
        if button != BTN_LEFT {
            return;
        }
        let Some(press) = self.desktop_press.take() else {
            return;
        };
        if press.revealed != self.desktop_reveal.is_some() {
            return;
        }
        if press.revealed {
            self.restore_desktop_reveal("desktop-click");
        } else {
            self.begin_desktop_reveal();
        }
    }

    /// Follows the edit mode overlay being mapped, unmapped, destroyed or
    /// changing its keyboard interactivity. A reveal the user had already
    /// asked for is left as it is.
    pub(in crate::compositor) fn sync_desktop_reveal_for_edit_mode(&mut self) {
        let editing = self.layer_surfaces.values().any(|role| {
            role.mapped
                && role.namespace == EDIT_MODE_NAMESPACE
                && role.committed.keyboard_interactivity != KeyboardInteractivity::None
        });
        if editing {
            if self.desktop_reveal.is_none()
                && self.begin_desktop_reveal()
                && let Some(reveal) = self.desktop_reveal.as_mut()
            {
                reveal.for_edit_mode = true;
            }
        } else if self
            .desktop_reveal
            .as_ref()
            .is_some_and(|reveal| reveal.for_edit_mode)
        {
            self.restore_desktop_reveal("edit-mode-closed");
        }
    }

    /// Show Desktop shortcut. Returns true when windows moved.
    pub(in crate::compositor) fn toggle_desktop_reveal(&mut self) -> bool {
        if self.desktop_reveal.is_some() {
            self.restore_desktop_reveal("shortcut");
            true
        } else {
            self.begin_desktop_reveal()
        }
    }

    fn begin_desktop_reveal(&mut self) -> bool {
        let location = WorkspaceLocation::Regular(self.active_workspace());
        if self.workspace_manager.visible_special_workspace().is_some() {
            return false;
        }
        // Slivers land inside the usable area so the top bar never covers
        // them; the push direction is taken on the full output.
        let output = self.output_geometry_for_location(location);
        let usable = self.usable_output_geometry_for_location(location);
        let sliver = (output.width.min(output.height) * SLIVER_OUTPUT_FRACTION)
            .clamp(SLIVER_MIN_PX, SLIVER_MAX_PX);
        let candidates = self
            .window_stacking
            .iter()
            .copied()
            .filter(|window_id| {
                self.window(*window_id).is_some_and(|window| {
                    window.is_workspace_managed()
                        && window.kind == DesktopWindowKind::Managed
                        && !window.state.is_minimized()
                        && window.state.mode() != ToplevelMode::Fullscreen
                        && window.management.map(|management| management.location())
                            == Some(location)
                })
            })
            .collect::<Vec<_>>();
        let mut windows = Vec::new();
        for window_id in candidates {
            let Some(root_surface_id) = self.window(window_id).map(|window| window.root_surface_id)
            else {
                continue;
            };
            let Some(geometry) = self.desktop_reveal_geometry(root_surface_id) else {
                continue;
            };
            let original = geometry.placement;
            let rect = (
                f64::from(original.local_x),
                f64::from(original.local_y),
                f64::from(geometry.width.max(1)),
                f64::from(geometry.height.max(1)),
            );
            let (target_x, target_y) = radial_reveal_origin(rect, output, usable, sliver);
            let revealed = SurfacePlacement {
                local_x: target_x.round() as i32,
                local_y: target_y.round() as i32,
                ..original
            };
            if revealed == original {
                continue;
            }
            if self.move_window_for_desktop_reveal(window_id, geometry, revealed) {
                windows.push(RevealedWindow {
                    window_id,
                    original,
                    revealed,
                });
            }
        }
        if windows.is_empty() {
            return false;
        }
        eprintln!(
            "typhon.desktop_reveal event=reveal windows={}",
            windows.len()
        );
        self.desktop_reveal = Some(DesktopReveal {
            location,
            windows,
            for_edit_mode: false,
        });
        true
    }

    /// Slides every revealed window back. Windows moved by someone else since
    /// the reveal keep their new position.
    pub(in crate::compositor) fn restore_desktop_reveal(&mut self, reason: &'static str) {
        let Some(reveal) = self.desktop_reveal.take() else {
            return;
        };
        let mut restored = 0usize;
        for entry in reveal.windows {
            let Some(root_surface_id) = self
                .window(entry.window_id)
                .map(|window| window.root_surface_id)
            else {
                continue;
            };
            let Some(geometry) = self.desktop_reveal_geometry(root_surface_id) else {
                continue;
            };
            if geometry.placement != entry.revealed {
                continue;
            }
            if self.move_window_for_desktop_reveal(entry.window_id, geometry, entry.original) {
                restored += 1;
            }
        }
        eprintln!(
            "typhon.desktop_reveal event=restore reason={reason} windows={restored} location={:?}",
            reveal.location
        );
    }

    /// Frame geometry the user sees: the visual geometry when one is
    /// installed (X11 frames, mode transitions), else the committed one.
    fn desktop_reveal_geometry(&self, root_surface_id: u32) -> Option<WindowGeometry> {
        self.current_visual_root_window_geometry(root_surface_id)
            .or_else(|| self.current_root_window_geometry(root_surface_id))
    }

    fn move_window_for_desktop_reveal(
        &mut self,
        window_id: WindowId,
        current: WindowGeometry,
        placement: SurfacePlacement,
    ) -> bool {
        let Some(window) = self.window(window_id) else {
            return false;
        };
        let root_surface_id = window.root_surface_id;
        let compositor_managed_x11 = matches!(window.backend, WindowBackend::X11(_))
            && window.is_normal_x11_role()
            && window.x11_placement_policy == Some(X11PlacementPolicy::CompositorManaged);
        let previous_visual = current;
        let target = WindowGeometry::new(placement, current.width, current.height);
        let moved = if compositor_managed_x11 {
            self.set_x11_frame_geometry_and_surface_placement_with_cause(
                window_id,
                target,
                X11GeometryAuthoritySource::CompositorPolicy,
                RenderGenerationCause::WindowMove,
            )
        } else {
            self.set_surface_placement_with_cause(
                root_surface_id,
                placement,
                RenderGenerationCause::WindowMove,
            )
        };
        if !moved {
            return false;
        }
        let animated_target =
            WindowGeometry::new(placement, previous_visual.width, previous_visual.height);
        self.animate_toplevel_visual_geometry(
            root_surface_id,
            previous_visual,
            animated_target,
            PresentationAnimationKind::ProgrammaticMove,
        );
        self.mark_astrea_toplevel_dirty(window_id);
        true
    }
}

/// New origin for a window `rect` (x, y, width, height) pushed away from the
/// output centre along the line through its own centre. The direction is
/// measured in output-normalised units, so a window halfway to a corner heads
/// for that corner on any aspect ratio. The push stops as soon as only
/// `sliver` pixels of the window remain inside `usable` on the axis it leaves
/// by; a diagonal push therefore parks the window in a corner.
pub(super) fn radial_reveal_origin(
    rect: (f64, f64, f64, f64),
    output: OutputRect,
    usable: OutputRect,
    sliver: f64,
) -> (f64, f64) {
    let (x, y, width, height) = rect;
    let centre_x = output.x + output.width / 2.0;
    let centre_y = output.y + output.height / 2.0;
    let mut dx = (x + width / 2.0 - centre_x) / output.width.max(1.0);
    let mut dy = (y + height / 2.0 - centre_y) / output.height.max(1.0);
    // A (nearly) centred window has no stable direction of its own: a few
    // pixels would decide between up and left. Send it sideways instead.
    if dx.hypot(dy) < CENTRED_WINDOW_RADIUS {
        dx = if dx > 0.0 { 0.5 } else { -0.5 };
        dy = 0.0;
    }
    // Back to pixels: one normalised unit is the output's width or height.
    let ux = dx * output.width;
    let uy = dy * output.height;
    let travel = |position: f64, size: f64, delta: f64, low: f64, high: f64| {
        if delta < 0.0 {
            // Far edge must reach `low + sliver`.
            ((position + size) - (low + sliver)) / -delta
        } else if delta > 0.0 {
            // Near edge must reach `high - sliver`.
            ((high - sliver) - position) / delta
        } else {
            f64::INFINITY
        }
    };
    let tx = travel(x, width, ux, usable.x, usable.x + usable.width);
    let ty = travel(y, height, uy, usable.y, usable.y + usable.height);
    let t = tx.min(ty).max(0.0);
    if !t.is_finite() {
        return (x, y);
    }
    (x + ux * t, y + uy * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output() -> OutputRect {
        OutputRect {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        }
    }

    fn revealed_state() -> CompositorState {
        CompositorState {
            desktop_reveal: Some(DesktopReveal {
                location: WorkspaceLocation::Regular(CompositorState::default().active_workspace()),
                windows: Vec::new(),
                for_edit_mode: false,
            }),
            ..CompositorState::default()
        }
    }

    fn move_pointer(state: &mut CompositorState, x: f64, y: f64) {
        state.last_pointer_x = x;
        state.last_pointer_y = y;
        state.desktop_reveal_on_pointer_motion();
    }

    #[test]
    fn desktop_click_acts_on_release() {
        let mut state = revealed_state();
        state.desktop_reveal_on_pointer_press(BTN_LEFT, None);
        assert!(state.desktop_reveal.is_some());
        move_pointer(&mut state, 4.0, 3.0);
        state.desktop_reveal_on_pointer_release(BTN_LEFT);
        assert!(state.desktop_reveal.is_none());
    }

    #[test]
    fn rubber_band_is_not_a_desktop_click_even_when_it_returns() {
        let mut state = revealed_state();
        state.desktop_reveal_on_pointer_press(BTN_LEFT, None);
        move_pointer(&mut state, 200.0, 100.0);
        move_pointer(&mut state, 0.0, 0.0);
        state.desktop_reveal_on_pointer_release(BTN_LEFT);
        assert!(state.desktop_reveal.is_some());
    }

    #[test]
    fn second_button_cancels_a_desktop_click() {
        let mut state = revealed_state();
        state.send_pointer_button(BTN_LEFT, true);
        assert!(state.desktop_press.is_some());
        state.send_pointer_button(0x111, true);
        state.send_pointer_button(BTN_LEFT, false);
        assert!(state.desktop_reveal.is_some());
    }

    #[test]
    fn windows_brought_back_during_the_click_stay() {
        let mut state = revealed_state();
        state.desktop_reveal_on_pointer_press(BTN_LEFT, None);
        state.restore_desktop_reveal("test");
        state.desktop_reveal_on_pointer_release(BTN_LEFT);
        assert!(state.desktop_reveal.is_none());
    }

    #[test]
    fn left_window_slides_left_leaving_a_sliver() {
        let (x, y) = radial_reveal_origin((100.0, 340.0, 600.0, 400.0), output(), output(), 40.0);
        assert!((x + 600.0 - 40.0).abs() < 1e-6, "x={x}");
        assert!((y - 340.0).abs() < 1e-6, "y={y}");
    }

    #[test]
    fn corner_window_heads_for_its_corner() {
        let (x, y) = radial_reveal_origin((1400.0, 700.0, 400.0, 300.0), output(), output(), 40.0);
        assert!(x > 1400.0 && y > 700.0, "x={x} y={y}");
        let right_sliver = 1920.0 - x;
        let bottom_sliver = 1080.0 - y;
        assert!(
            (right_sliver - 40.0).abs() < 1e-6 || (bottom_sliver - 40.0).abs() < 1e-6,
            "x={x} y={y}"
        );
    }

    #[test]
    fn centred_window_goes_left() {
        let (x, y) = radial_reveal_origin((460.0, 240.0, 1000.0, 600.0), output(), output(), 40.0);
        assert!((x + 1000.0 - 40.0).abs() < 1e-6, "x={x}");
        assert!((y - 240.0).abs() < 1e-6, "y={y}");
    }

    #[test]
    fn sliver_stays_below_the_top_bar() {
        let usable = OutputRect {
            x: 0.0,
            y: 40.0,
            width: 1920.0,
            height: 1040.0,
        };
        let (_, y) = radial_reveal_origin((860.0, 50.0, 200.0, 100.0), output(), usable, 40.0);
        assert!((y + 100.0 - (40.0 + 40.0)).abs() < 1e-6, "y={y}");
    }
}
