//! Agent input: pointer and keyboard events delivered straight to one
//! window's client, without touching the user's seat state (focus, pointer
//! position, held keys).
//!
//! The agent enters, acts and stays entered until it stops driving the window:
//! Xwayland discards input whose `leave` arrives with it. A client the user is
//! on is refused, because its `wl_pointer`/`wl_keyboard` can hold only one
//! focus, and the agent leaves before the user's focus reaches its client.
//!
//! Access is off until the user grants an application: a request only becomes
//! a grant through a physical key binding, and another binding revokes all.

use std::{
    fs::File,
    io::Write,
    os::fd::{AsFd, FromRawFd},
};

use wayland_server::{
    Resource, WEnum,
    protocol::{wl_keyboard, wl_pointer, wl_surface},
};

use super::input::{send_pointer_frame_if_supported, wayland_event_time};
use super::*;
use crate::agent_keys::KeySequence;
use crate::render_backend::buffer::BufferSize;

/// How long a driven window stays awake after the last action.
const AGENT_DRIVE_NS: u64 = 1_500_000_000;
/// How long a grant request waits for the user's confirmation.
const AGENT_REQUEST_NS: u64 = 30_000_000_000;
/// Motion events between a drag's press and release.
const AGENT_DRAG_STEPS: u32 = 12;
/// Quiet time after a request expires, so a late key press meant for it cannot
/// confirm a different one.
const AGENT_REQUEST_GAP_NS: u64 = 10_000_000_000;
/// Applications that are never granted: they ask for or hold secrets.
const NEVER_GRANTED: [&str; 6] = [
    "polkit",
    "pinentry",
    "keyring",
    "gcr-prompter",
    "astrea-shell",
    "lockscreen",
];

/// The agent's access policy and the surfaces it is currently entered on.
#[derive(Debug, Default)]
pub(super) struct AgentSeat {
    pointer: Option<wl_surface::WlSurface>,
    keyboard: Option<wl_surface::WlSurface>,
    /// The entered client holds an agent keymap that must be restored.
    keymap_replaced: bool,
    release_at_ns: Option<u64>,
    /// Isolated instances only: every window is granted.
    allow_all: bool,
    granted: Vec<String>,
    /// Application awaiting confirmation, and when the request expires.
    pending: Option<(String, u64)>,
}

/// A managed window an agent can look at and act on.
#[derive(Debug, Clone)]
pub struct AgentWindow {
    pub id: WindowId,
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub minimized: bool,
    /// The user's keyboard or pointer is on this window's client.
    pub user_busy: bool,
}

/// A window's committed surface tree flattened to its own origin, so window
/// coordinates are the pixels of an image composed from `surfaces`.
#[derive(Debug)]
pub struct AgentWindowImage {
    pub width: u32,
    pub height: u32,
    pub surfaces: Vec<RenderableSurface>,
}

impl CompositorState {
    fn agent_window_granted(&self, window_id: WindowId) -> bool {
        self.window(window_id).is_some_and(|window| {
            window.kind == DesktopWindowKind::Managed
                && window.is_normal_x11_role()
                && (self.agent.allow_all
                    || window
                        .metadata
                        .app_id
                        .as_ref()
                        .is_some_and(|app_id| self.agent.granted.contains(app_id)))
        })
    }

    pub(super) fn agent_request_grant(
        &mut self,
        app_id: &str,
        now_ns: u64,
    ) -> Result<(), &'static str> {
        let lower = app_id.to_ascii_lowercase();
        if app_id.is_empty() || NEVER_GRANTED.iter().any(|name| lower.contains(name)) {
            return Err("application_not_grantable");
        }
        if self.agent.granted.iter().any(|granted| granted == app_id) {
            return Ok(());
        }
        // One request at a time, and only the stop binding cancels one, so it
        // cannot be swapped under the user's finger.
        if self
            .agent
            .pending
            .as_ref()
            .is_some_and(|(pending, expires)| {
                pending != app_id && now_ns < expires.saturating_add(AGENT_REQUEST_GAP_NS)
            })
        {
            return Err("request_already_pending");
        }
        self.agent.pending = Some((app_id.to_string(), now_ns.saturating_add(AGENT_REQUEST_NS)));
        Ok(())
    }

    pub(super) fn agent_pending(&self, now_ns: u64) -> Option<&str> {
        self.agent
            .pending
            .as_ref()
            .filter(|(_, expires)| *expires > now_ns)
            .map(|(app_id, _)| app_id.as_str())
    }

    fn agent_confirm_grant(&mut self, now_ns: u64) -> Option<String> {
        if self.session_lock.hides_content() {
            return None;
        }
        let app_id = self.agent_pending(now_ns)?.to_string();
        self.agent.pending = None;
        if !self.agent.granted.contains(&app_id) {
            self.agent.granted.push(app_id.clone());
        }
        Some(app_id)
    }

    pub(super) fn agent_granted(&self) -> &[String] {
        &self.agent.granted
    }

    /// Withdraws one application, or every one with `None`. A pending request
    /// is left alone.
    pub(super) fn agent_revoke(&mut self, app_id: Option<&str>) {
        match app_id {
            Some(app_id) => {
                self.agent.granted.retain(|granted| granted != app_id);
            }
            None => {
                self.agent.granted.clear();
                self.agent.allow_all = false;
            }
        }
        if self
            .agent_awake_window
            .is_some_and(|window_id| !self.agent_window_granted(window_id))
        {
            self.agent_set_awake(None);
        }
        self.agent_pointer_hide();
    }

    /// Wakes a granted window and keeps it awake for the drive period.
    pub(super) fn agent_drive(
        &mut self,
        window_id: WindowId,
        now_ns: u64,
    ) -> Result<(), &'static str> {
        if self.session_lock.hides_content() {
            return Err("session_locked");
        }
        if !self.agent_window_granted(window_id) {
            return Err("not_granted");
        }
        self.agent_set_awake(Some(window_id));
        self.agent.release_at_ns = Some(now_ns.saturating_add(AGENT_DRIVE_NS));
        Ok(())
    }

    pub(super) fn agent_next_deadline_ns(&self) -> Option<u64> {
        [self.agent.release_at_ns, self.agent_pointer_deadline_ns()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Returns whether the agent's pointer changed what has to be drawn.
    pub(super) fn agent_tick(&mut self, now_ns: u64) -> bool {
        if self
            .agent
            .release_at_ns
            .is_some_and(|release_at| release_at <= now_ns)
        {
            self.agent_set_awake(None);
        }
        self.agent_pointer_tick(now_ns)
    }

    /// Where the window image's origin is on screen, unless it is not shown.
    fn agent_window_screen_origin(&self, window_id: WindowId) -> Option<(f64, f64)> {
        let window = self.window(window_id)?;
        if window.state.is_minimized()
            || !self.surface_is_visible_in_active_scene(window.root_surface_id)
        {
            return None;
        }
        let surfaces = self.lifecycle_surface_candidates(window_id, window.root_surface_id);
        let origins = super::render::surface_origins(&surfaces);
        let left = origins.iter().map(|&(x, _)| x).min()?;
        let top = origins.iter().map(|&(_, y)| y).min()?;
        Some((f64::from(left), f64::from(top)))
    }

    /// Shows the agent's pointer going to a window-image point, pressing there
    /// or dragging on to `drag_to`. Returns how long the move takes.
    pub(super) fn agent_show_pointer(
        &mut self,
        window_id: WindowId,
        (x, y): (f64, f64),
        press: bool,
        drag_to: Option<(f64, f64)>,
        now_ns: u64,
    ) -> u64 {
        let Some((left, top)) = self.agent_window_screen_origin(window_id) else {
            self.agent_pointer_hide();
            return 0;
        };
        self.agent_pointer_move(
            (left + x, top + y),
            now_ns,
            press,
            drag_to.map(|(to_x, to_y)| (left + to_x, top + to_y)),
        )
    }

    pub(super) fn agent_windows(&self) -> Vec<AgentWindow> {
        self.window_stacking
            .iter()
            .filter_map(|id| {
                let window = self.window(*id)?;
                self.agent_window_granted(*id).then(|| AgentWindow {
                    id: *id,
                    app_id: window.metadata.app_id.clone(),
                    title: window.metadata.title.clone(),
                    minimized: window.state.is_minimized(),
                    user_busy: self
                        .surface_resource_by_id(window.root_surface_id)
                        .is_some_and(|surface| self.agent_target_is_user_busy(&surface)),
                })
            })
            .collect()
    }

    fn agent_target_is_user_busy(&self, surface: &wl_surface::WlSurface) -> bool {
        [self.pointer_surface.as_ref(), self.focused_surface.as_ref()]
            .into_iter()
            .flatten()
            .any(|user| user.id().same_client_as(&surface.id()))
    }

    /// Input is only accepted while the window is being driven, which is what
    /// guarantees a later `agent_set_awake(None)` leaves it again.
    fn agent_check_driving(&self, window_id: WindowId) -> Result<(), &'static str> {
        if self.session_lock.hides_content() {
            return Err("session_locked");
        }
        if self.agent_awake_window != Some(window_id) {
            return Err("not_driving");
        }
        Ok(())
    }

    fn agent_window_image(&self, window_id: WindowId) -> Result<AgentWindowImage, &'static str> {
        if self.session_lock.hides_content() {
            return Err("session_locked");
        }
        if !self.agent_window_granted(window_id) {
            return Err("not_granted");
        }
        let window = self.window(window_id).ok_or("window_gone")?;
        // Includes the retained surfaces of a minimized window, which keep
        // receiving its commits.
        let mut surfaces = self.lifecycle_surface_candidates(window_id, window.root_surface_id);
        if surfaces.is_empty() {
            return Err("not_ready");
        }
        let origins = super::render::surface_origins(&surfaces);
        let extent = |surface: &RenderableSurface| {
            surface.render_target_size.unwrap_or(BufferSize {
                width: surface.width,
                height: surface.height,
            })
        };
        let left = origins.iter().map(|&(x, _)| i64::from(x)).min();
        let top = origins.iter().map(|&(_, y)| i64::from(y)).min();
        let (Some(left), Some(top)) = (left, top) else {
            return Err("not_ready");
        };
        let mut width = 0;
        let mut height = 0;
        for (surface, &(x, y)) in surfaces.iter_mut().zip(&origins) {
            let size = extent(surface);
            let x = i64::from(x) - left;
            let y = i64::from(y) - top;
            width = width.max(x + i64::from(size.width));
            height = height.max(y + i64::from(size.height));
            surface.x = 0;
            surface.y = 0;
            surface.placement = SurfacePlacement::absolute_root_at(x as i32, y as i32);
            surface.render_placement = None;
            surface.visual_clip = None;
        }
        let width = u32::try_from(width).map_err(|_| "not_ready")?;
        let height = u32::try_from(height).map_err(|_| "not_ready")?;
        if width == 0 || height == 0 {
            return Err("not_ready");
        }
        Ok(AgentWindowImage {
            width,
            height,
            surfaces,
        })
    }

    /// The topmost surface of the window accepting input at window-image
    /// coordinates (`x`, `y`), with the surface-local position.
    fn agent_surface_at(
        &self,
        window_id: WindowId,
        x: f64,
        y: f64,
    ) -> Result<(wl_surface::WlSurface, f64, f64), &'static str> {
        let image = self.agent_window_image(window_id)?;
        let origins = super::render::surface_origins(&image.surfaces);
        image
            .surfaces
            .iter()
            .zip(origins)
            .rev()
            .find_map(|(surface, (left, top))| {
                let size = surface.render_target_size.unwrap_or(BufferSize {
                    width: surface.width,
                    height: surface.height,
                });
                let local_x = x - f64::from(left);
                let local_y = y - f64::from(top);
                let inside = local_x >= 0.0
                    && local_y >= 0.0
                    && local_x < f64::from(size.width)
                    && local_y < f64::from(size.height);
                (inside && self.surface_accepts_input_at(surface, local_x, local_y))
                    .then(|| self.surface_resource_by_id(surface.surface_id))
                    .flatten()
                    .map(|resource| (resource, local_x, local_y))
            })
            .ok_or("no_surface_at_point")
    }

    fn agent_pointers_for(&self, surface: &wl_surface::WlSurface) -> Vec<wl_pointer::WlPointer> {
        self.pointer_resources
            .iter()
            .filter(|pointer| {
                pointer.is_alive() && resource_belongs_to_surface_client(*pointer, surface)
            })
            .cloned()
            .collect()
    }

    fn agent_release_pointer(&mut self) {
        let Some(surface) = self.agent.pointer.take().filter(Resource::is_alive) else {
            return;
        };
        for pointer in self.agent_pointers_for(&surface) {
            let serial = self.next_configure_serial();
            let _ = pointer.send_event(wl_pointer::Event::Leave {
                serial,
                surface: surface.clone(),
            });
            send_pointer_frame_if_supported(&pointer);
        }
    }

    fn agent_release_keyboard(&mut self) {
        let Some(surface) = self.agent.keyboard.take().filter(Resource::is_alive) else {
            return;
        };
        let restore = std::mem::take(&mut self.agent.keymap_replaced);
        for keyboard in self.agent_keyboards_for(&surface) {
            // Restored here rather than right after typing: Xwayland may read
            // queued keys through whatever keymap is newest.
            if restore {
                self.keyboard_state.send_keymap(&keyboard);
            }
            let serial = self.next_configure_serial();
            let _ = keyboard.send_event(wl_keyboard::Event::Leave {
                serial,
                surface: surface.clone(),
            });
        }
    }

    /// Called before the user's pointer or keyboard enters `surface`.
    pub(super) fn agent_yield_to_user(&mut self, surface: &wl_surface::WlSurface) {
        let shares_client = |held: &Option<wl_surface::WlSurface>| {
            held.as_ref()
                .is_some_and(|held| held.id().same_client_as(&surface.id()))
        };
        if shares_client(&self.agent.pointer) {
            self.agent_release_pointer();
        }
        if shares_client(&self.agent.keyboard) {
            self.agent_release_keyboard();
        }
    }

    fn agent_keyboards_for(&self, surface: &wl_surface::WlSurface) -> Vec<wl_keyboard::WlKeyboard> {
        self.keyboard_resources
            .iter()
            .filter(|keyboard| {
                keyboard.is_alive() && resource_belongs_to_surface_client(*keyboard, surface)
            })
            .cloned()
            .collect()
    }

    /// Moves onto the surface at the point, entering it if the agent is not
    /// already on it, and runs `act` for each of the client's pointers with the
    /// surface-local position.
    fn agent_with_pointer(
        &mut self,
        window_id: WindowId,
        x: f64,
        y: f64,
        act: impl Fn(&mut Self, &wl_pointer::WlPointer, f64, f64),
    ) -> Result<(), &'static str> {
        self.agent_check_driving(window_id)?;
        let (surface, local_x, local_y) = self.agent_surface_at(window_id, x, y)?;
        if self.agent_target_is_user_busy(&surface) {
            return Err("client_busy");
        }
        let pointers = self.agent_pointers_for(&surface);
        if pointers.is_empty() {
            return Err("client_has_no_pointer");
        }
        // Staying entered keeps hover state, such as an open submenu, alive.
        let entered = self.agent.pointer.as_ref() == Some(&surface);
        if !entered {
            self.agent_release_pointer();
            self.agent.pointer = Some(surface.clone());
        }
        for pointer in &pointers {
            if !entered {
                // Deliberately not recorded in the user's enter serials: a
                // cursor set in reply to the agent must not change the user's.
                let serial = self.next_configure_serial();
                let _ = pointer.send_event(wl_pointer::Event::Enter {
                    serial,
                    surface: surface.clone(),
                    surface_x: local_x,
                    surface_y: local_y,
                });
                send_pointer_frame_if_supported(pointer);
            }
            send_agent_motion(pointer, local_x, local_y);
            act(self, pointer, local_x, local_y);
        }
        Ok(())
    }

    pub(super) fn agent_click(
        &mut self,
        window_id: WindowId,
        x: f64,
        y: f64,
        button: u32,
    ) -> Result<(), &'static str> {
        self.agent_with_pointer(window_id, x, y, |state, pointer, _, _| {
            state.agent_send_button(pointer, button, wl_pointer::ButtonState::Pressed);
            state.agent_send_button(pointer, button, wl_pointer::ButtonState::Released);
        })
    }

    /// Hovers the pointer over a point.
    pub(super) fn agent_move(
        &mut self,
        window_id: WindowId,
        x: f64,
        y: f64,
    ) -> Result<(), &'static str> {
        self.agent_with_pointer(window_id, x, y, |_, _, _, _| {})
    }

    /// Presses at one point, moves to another and releases there.
    pub(super) fn agent_drag(
        &mut self,
        window_id: WindowId,
        (x, y): (f64, f64),
        (to_x, to_y): (f64, f64),
        button: u32,
    ) -> Result<(), &'static str> {
        self.agent_with_pointer(window_id, x, y, |state, pointer, local_x, local_y| {
            state.agent_send_button(pointer, button, wl_pointer::ButtonState::Pressed);
            // Toolkits start a drag only after seeing motion past a threshold.
            for step in 1..=AGENT_DRAG_STEPS {
                let t = f64::from(step) / f64::from(AGENT_DRAG_STEPS);
                send_agent_motion(pointer, local_x + (to_x - x) * t, local_y + (to_y - y) * t);
            }
            state.agent_send_button(pointer, button, wl_pointer::ButtonState::Released);
        })
    }

    fn agent_send_button(
        &mut self,
        pointer: &wl_pointer::WlPointer,
        button: u32,
        pressed: wl_pointer::ButtonState,
    ) {
        let serial = self.next_configure_serial();
        let _ = pointer.send_event(wl_pointer::Event::Button {
            serial,
            time: wayland_event_time(),
            button,
            state: WEnum::Value(pressed),
        });
        send_pointer_frame_if_supported(pointer);
    }

    /// Scrolls by wheel notches; positive `dy` scrolls down.
    pub(super) fn agent_scroll(
        &mut self,
        window_id: WindowId,
        x: f64,
        y: f64,
        dx: i32,
        dy: i32,
    ) -> Result<(), &'static str> {
        let notches = |steps: i32| match steps {
            0 => PointerAxisComponent::absent(),
            steps => PointerAxisComponent {
                continuous: Some(f64::from(steps) * 15.0),
                value120: Some(steps.saturating_mul(120)),
                discrete: Some(steps),
                stopped: false,
            },
        };
        self.agent_with_pointer(window_id, x, y, |_, pointer, _, _| {
            state::send_pointer_axis_frame_to_resource(
                pointer,
                PointerAxisFrame {
                    timestamp_usec: u64::from(wayland_event_time()) * 1_000,
                    source: PointerAxisSource::Wheel,
                    horizontal: notches(dx),
                    vertical: notches(dy),
                },
            );
        })
    }

    pub(super) fn agent_keys(
        &mut self,
        window_id: WindowId,
        sequence: &KeySequence,
    ) -> Result<(), &'static str> {
        self.agent_check_driving(window_id)?;
        let root = self.window(window_id).ok_or("window_gone")?.root_surface_id;
        let surface = self.surface_resource_by_id(root).ok_or("window_gone")?;
        if self.agent_target_is_user_busy(&surface) {
            return Err("client_busy");
        }
        let keyboards = self.agent_keyboards_for(&surface);
        if keyboards.is_empty() {
            return Err("client_has_no_keyboard");
        }
        // Created up front so a failure types nothing.
        let (keymap, size) = keymap_fd(&sequence.keymap).map_err(|_| "keymap_unavailable")?;
        let entered = self
            .agent
            .keyboard
            .as_ref()
            .is_some_and(|held| held == &surface);
        if !entered {
            self.agent_release_keyboard();
            self.agent.keyboard = Some(surface.clone());
        }
        self.agent.keymap_replaced = true;
        for (index, keyboard) in keyboards.iter().enumerate() {
            if !entered {
                let serial = self.next_configure_serial();
                let _ = keyboard.send_event(wl_keyboard::Event::Enter {
                    serial,
                    surface: surface.clone(),
                    keys: Vec::new(),
                });
            }
            // A client with several keyboard resources gets the text once.
            if index == 0 {
                let _ = keyboard.send_event(wl_keyboard::Event::Keymap {
                    format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                    fd: keymap.as_fd(),
                    size,
                });
                self.agent_send_presses(keyboard, &sequence.keys);
            }
        }
        Ok(())
    }

    fn agent_send_presses(&mut self, keyboard: &wl_keyboard::WlKeyboard, keys: &[(u32, u32)]) {
        let mut held = 0;
        self.agent_send_modifiers(keyboard, held, 0);
        for &(code, modifiers) in keys {
            if modifiers != held {
                held = modifiers;
                self.agent_send_modifiers(keyboard, held, 0);
            }
            for pressed in [
                wl_keyboard::KeyState::Pressed,
                wl_keyboard::KeyState::Released,
            ] {
                let serial = self.next_configure_serial();
                let _ = keyboard.send_event(wl_keyboard::Event::Key {
                    serial,
                    time: wayland_event_time(),
                    key: code,
                    state: WEnum::Value(pressed),
                });
            }
        }
        if held != 0 {
            self.agent_send_modifiers(keyboard, 0, 0);
        }
    }

    fn agent_send_modifiers(
        &mut self,
        keyboard: &wl_keyboard::WlKeyboard,
        depressed: u32,
        group: u32,
    ) {
        let serial = self.next_configure_serial();
        let _ = keyboard.send_event(wl_keyboard::Event::Modifiers {
            serial,
            mods_depressed: depressed,
            mods_latched: 0,
            mods_locked: 0,
            group,
        });
    }

    fn agent_set_awake(&mut self, window_id: Option<WindowId>) {
        if window_id.is_none() {
            self.agent.release_at_ns = None;
        }
        if self.agent_awake_window != window_id {
            self.agent_release_pointer();
            self.agent_release_keyboard();
            self.agent_awake_window = window_id;
            // Moves its callbacks between the queues and queues the configure
            // that lifts or restores `suspended`.
            self.refresh_frame_work_visibility();
        }
    }
}

fn send_agent_motion(pointer: &wl_pointer::WlPointer, x: f64, y: f64) {
    let _ = pointer.send_event(wl_pointer::Event::Motion {
        time: wayland_event_time(),
        surface_x: x,
        surface_y: y,
    });
    send_pointer_frame_if_supported(pointer);
}

/// An anonymous file holding a keymap with its trailing NUL.
fn keymap_fd(keymap: &str) -> std::io::Result<(File, u32)> {
    // SAFETY: the name is a valid C string; the descriptor is owned below.
    let fd = unsafe { libc::memfd_create(c"typhon-agent-keymap".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` was just created and has no other owner.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(keymap.as_bytes())?;
    file.write_all(&[0])?;
    let size = u32::try_from(keymap.len() + 1).map_err(std::io::Error::other)?;
    Ok((file, size))
}

impl OwnCompositorServer {
    /// For isolated instances that have no user to ask.
    pub fn agent_allow_all(&mut self) {
        self.state.agent.allow_all = true;
    }

    /// The physical confirm binding: grants the pending request, if any.
    pub fn agent_confirm_grant(&mut self, now_ns: u64) -> Option<String> {
        self.state.agent_confirm_grant(now_ns)
    }

    /// The physical stop binding: revokes everything and leaves at once.
    pub fn agent_stop(&mut self) {
        self.state.agent.pending = None;
        self.state.agent_revoke(None);
        let _ = self.flush_wayland_clients();
    }

    pub fn agent_window_image(
        &self,
        window_id: WindowId,
    ) -> Result<AgentWindowImage, &'static str> {
        self.state.agent_window_image(window_id)
    }

    pub fn agent_minimize_window(&mut self, window_id: WindowId) -> bool {
        let outcome = self.state.minimize_desktop_window_outcome(window_id);
        self.publish_astrea_toplevel_updates();
        let _ = self.flush_wayland_clients();
        matches!(outcome, WindowActionOutcome::Changed)
    }
}
