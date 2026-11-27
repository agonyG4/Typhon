use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowActionOutcome {
    Changed,
    NoChange,
    Unavailable,
}

impl CompositorState {
    pub(in crate::compositor) fn toggle_focused_window_layout(&mut self) -> bool {
        self.toggle_focused_tiled_layout()
    }

    pub(in crate::compositor) fn activate_desktop_window_action(
        &mut self,
        window_id: WindowId,
    ) -> WindowActionOutcome {
        match self.activate_desktop_window(window_id, WindowFocusReason::ShellActivation) {
            WindowActivationOutcome::Changed => WindowActionOutcome::Changed,
            WindowActivationOutcome::NoChange => WindowActionOutcome::NoChange,
            WindowActivationOutcome::Unavailable => WindowActionOutcome::Unavailable,
        }
    }

    pub(in crate::compositor) fn close_desktop_window_outcome(
        &mut self,
        window_id: WindowId,
    ) -> WindowActionOutcome {
        let Some(window) = self.window(window_id).cloned() else {
            return WindowActionOutcome::Unavailable;
        };
        if window.kind != DesktopWindowKind::Managed || !window.is_normal_x11_role() {
            return WindowActionOutcome::Unavailable;
        }
        match window.backend {
            WindowBackend::X11(_) => {
                self.backend_commands.push(
                    crate::compositor::window_backend::WindowBackendCommand::Close {
                        window: window_id,
                    },
                );
                WindowActionOutcome::Changed
            }
            WindowBackend::Xdg(_) => {
                if self
                    .toplevel_surfaces
                    .get(&window.root_surface_id)
                    .and_then(|role| role.toplevel.send_event(xdg_toplevel::Event::Close).ok())
                    .is_none()
                {
                    return WindowActionOutcome::Unavailable;
                }
                // Satellite translates Close into WM_DELETE_WINDOW. Keep its
                // X11 buffers live until the client actually unmaps or destroys
                // the role: pinning a presented DMA-BUF here can delay a final
                // X11 Present/Wayland release that the client is waiting for.
                // The normal unmap and role-teardown paths still prepare the
                // exit animation from the last physically presented content.
                if !window.x11_proxy_client {
                    self.reserve_pending_close(window.root_surface_id);
                }
                WindowActionOutcome::Changed
            }
        }
    }

    pub(in crate::compositor) fn minimize_desktop_window_outcome(
        &mut self,
        window_id: WindowId,
    ) -> WindowActionOutcome {
        let Some(window) = self.window(window_id) else {
            return WindowActionOutcome::Unavailable;
        };
        if window.kind != DesktopWindowKind::Managed || !window.is_normal_x11_role() {
            return WindowActionOutcome::Unavailable;
        }
        if window.state.is_minimized() {
            return WindowActionOutcome::NoChange;
        }
        if self.minimize_desktop_window(window_id) {
            WindowActionOutcome::Changed
        } else {
            WindowActionOutcome::Unavailable
        }
    }

    pub(in crate::compositor) fn restore_minimized_desktop_window_outcome(
        &mut self,
        window_id: WindowId,
    ) -> WindowActionOutcome {
        let Some(window) = self.window(window_id) else {
            return WindowActionOutcome::Unavailable;
        };
        if window.kind != DesktopWindowKind::Managed || !window.is_normal_x11_role() {
            return WindowActionOutcome::Unavailable;
        }
        if !window.state.is_minimized() {
            return WindowActionOutcome::NoChange;
        }
        if self.restore_minimized_desktop_window(window_id) {
            WindowActionOutcome::Changed
        } else {
            WindowActionOutcome::Unavailable
        }
    }

    pub(in crate::compositor) fn restore_minimized_desktop_window_at_outcome(
        &mut self,
        window_id: WindowId,
        x: i32,
        y: i32,
    ) -> WindowActionOutcome {
        let Some(window) = self.window(window_id) else {
            return WindowActionOutcome::Unavailable;
        };
        if window.kind != DesktopWindowKind::Managed || !window.is_normal_x11_role() {
            return WindowActionOutcome::Unavailable;
        }
        if !window.state.is_minimized() {
            return WindowActionOutcome::NoChange;
        }
        if self.restore_minimized_desktop_window_at(window_id, x, y) {
            WindowActionOutcome::Changed
        } else {
            WindowActionOutcome::Unavailable
        }
    }
}
