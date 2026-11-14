//! Click-wallpaper-to-reveal-desktop, after macOS Sonoma: a left click on the
//! bare desktop slides every window of the active workspace to the nearest
//! side edge, leaving a sliver of each on screen. Clicking the desktop again,
//! activating any window or switching workspaces brings them back.
//!
//! Windows really move (compositor placement, no client resize), so hit
//! testing, damage, blur and screencast see the same thing the user does.

use super::*;
use crate::compositor::layer_shell::Layer;
use crate::presentation_animation_policy::PresentationAnimationKind;

/// Layer-shell namespace of Eclipse's full-output desktop input surface.
const DESKTOP_INTERACTION_NAMESPACE: &str = "astrea-desktop-interaction";
/// Logical pixels of each window left on screen while the desktop shows.
const SLIVER_MIN_PX: f64 = 32.0;
const SLIVER_MAX_PX: f64 = 72.0;
const SLIVER_OUTPUT_FRACTION: f64 = 0.03;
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
}

impl CompositorState {
    /// True when `root_surface_id` is the bare desktop: the wallpaper or
    /// Eclipse's desktop input surface.
    fn is_desktop_surface(&self, root_surface_id: u32) -> bool {
        self.layer_surfaces.get(&root_surface_id).is_some_and(|role| {
            role.committed.layer == Layer::Background
                || (role.committed.layer == Layer::Bottom
                    && role.namespace == DESKTOP_INTERACTION_NAMESPACE)
        })
    }

    /// Handles a pointer press before it is delivered. `root_surface_id` is
    /// the presentation owner root under the pointer, `None` for no surface.
    /// The press is always delivered afterwards.
    pub(in crate::compositor) fn desktop_reveal_on_pointer_press(
        &mut self,
        button: u32,
        root_surface_id: Option<u32>,
    ) {
        if button != BTN_LEFT {
            return;
        }
        let on_desktop = root_surface_id.is_none_or(|root| self.is_desktop_surface(root));
        if !on_desktop {
            return;
        }
        if self.desktop_reveal.is_some() {
            self.restore_desktop_reveal("desktop-click");
        } else {
            self.begin_desktop_reveal();
        }
    }

    fn begin_desktop_reveal(&mut self) {
        let location = WorkspaceLocation::Regular(self.active_workspace());
        if self.workspace_manager.visible_special_workspace().is_some() {
            return;
        }
        let output = self.output_geometry_for_location(location);
        let (ox, ow) = (output.x, output.width);
        let sliver = (ow * SLIVER_OUTPUT_FRACTION).clamp(SLIVER_MIN_PX, SLIVER_MAX_PX);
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
            let x = f64::from(original.local_x);
            let width = f64::from(geometry.width.max(1));
            let center = x + width / 2.0;
            let target_x = if center < ox + ow / 2.0 {
                ox + sliver - width
            } else {
                ox + ow - sliver
            };
            let revealed = SurfacePlacement {
                local_x: target_x.round() as i32,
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
            return;
        }
        eprintln!(
            "typhon.desktop_reveal event=reveal windows={}",
            windows.len()
        );
        self.desktop_reveal = Some(DesktopReveal { location, windows });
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
        let animated_target = WindowGeometry::new(
            placement,
            previous_visual.width,
            previous_visual.height,
        );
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
