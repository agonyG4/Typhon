//! Hidden windows that are told to paint for a moment.
//!
//! NVIDIA's driver only moves what an application holds out of video memory
//! when that application draws, which a hidden one never does. Not all of them
//! draw when they are no longer suspended, or know that state at all, so roused
//! windows look active as well. The keyboard focus stays where it is.

use super::{CompositorState, WindowId};

const ROUSED_NS: u64 = 1_500_000_000;

#[derive(Debug, Default)]
pub(super) struct Roused {
    windows: Vec<WindowId>,
    until_ns: u64,
}

impl Roused {
    pub(super) fn any(&self) -> bool {
        !self.windows.is_empty()
    }

    pub(super) fn contains(&self, window_id: WindowId) -> bool {
        self.windows.contains(&window_id)
    }

    pub(super) fn deadline_ns(&self) -> Option<u64> {
        self.any().then_some(self.until_ns)
    }
}

impl CompositorState {
    /// Returns how many windows these processes have.
    pub(super) fn rouse_windows(&mut self, pids: &[u32], now_ns: u64) -> usize {
        self.roused.windows = self
            .window_stacking
            .iter()
            .copied()
            .filter(|id| {
                self.window(*id).is_some_and(|window| {
                    // The process of an X11 window is that of its proxy.
                    !window.x11_proxy_client
                        && window.metadata.pid.is_some_and(|pid| pids.contains(&pid))
                })
            })
            .collect();
        self.roused.until_ns = now_ns.saturating_add(ROUSED_NS);
        self.refresh_frame_work_visibility();
        self.roused.windows.len()
    }

    /// Whether the client is to draw this window as the active one.
    pub(super) fn window_looks_active(&self, window_id: WindowId) -> bool {
        self.focused_window_id == Some(window_id) || self.roused.contains(window_id)
    }

    pub(super) fn settle_roused_windows(&mut self, now_ns: u64) {
        if self.roused.any() && self.roused.until_ns <= now_ns {
            self.roused.windows.clear();
            self.refresh_frame_work_visibility();
        }
    }
}
