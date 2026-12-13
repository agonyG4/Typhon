//! ext-session-lock-v1.
//!
//! A lock hides every normal surface from the active scene and from input the
//! moment it is requested. Lock surfaces are laid out through the layer-shell
//! machinery on the dedicated [`Layer::SessionLock`] layer (full output,
//! exclusive keyboard). `locked` is sent once a frame built after the lock has
//! been presented, so suspend-after-lock clients never race unlocked content.
//!
//! If the lock client dies the session stays locked (black screen) and a new
//! lock client may take over; there is no other way back.

use wayland_protocols::ext::session_lock::v1::server::{
    ext_session_lock_manager_v1, ext_session_lock_surface_v1, ext_session_lock_v1,
};

use super::layer_shell::{
    KeyboardInteractivity, Layer, LayerAnchors, LayerRequestedSize, LayerRoleResource,
};
use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum SessionLockPhase {
    #[default]
    Unlocked,
    /// Compositor accepted a durable local request; no client owns it yet.
    Pending,
    /// A live client owns the lock. `locked` may not have been sent yet.
    Locked,
    /// The owning client went away without unlocking. Content stays hidden
    /// until a new lock client unlocks.
    Abandoned,
}

#[derive(Debug, Default)]
pub(super) struct SessionLockState {
    phase: SessionLockPhase,
    owner: Option<ext_session_lock_v1::ExtSessionLockV1>,
    locked_sent: bool,
    // A local request cannot be cancelled by a client that has not locked.
    local_requested: bool,
    pub(super) agent_authority: crate::lock_intent::LockAgentAuthority,
    pub(super) scenery: super::login_reveal::LockScenery,
    /// Frame batches with a larger id were taken after content was hidden.
    blank_after_batch: Option<u64>,
    pending_outputs: std::collections::BTreeSet<OutputId>,
    /// Bumped on every phase change; feeds the input binding snapshot.
    generation: u64,
    capture_epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl SessionLockState {
    pub(super) const fn confirmed(&self)->bool{
        matches!(self.phase,SessionLockPhase::Locked)&&self.locked_sent
    }
    pub(super) const fn hides_content(&self) -> bool {
        !matches!(self.phase, SessionLockPhase::Unlocked)
    }

    pub(super) const fn generation(&self) -> u64 {
        self.generation
    }

    fn advance_generation(&mut self) {
        self.generation=self.generation.wrapping_add(1);
        self.capture_epoch.store(self.generation,std::sync::atomic::Ordering::Release);
    }
    pub(super) fn capture_ticket(&self)->CaptureTicket {
        CaptureTicket { epoch: self.capture_epoch.clone(), generation:self.generation }
    }
    #[cfg(test)]
    pub(super) const fn phase(&self) -> SessionLockPhase {
        self.phase
    }

    fn note_output_presented(&mut self,batch:u64,output:Option<OutputId>)->bool {
        if !self.blank_after_batch.is_some_and(|mark|batch>mark){return false;}
        output.is_some_and(|id|self.pending_outputs.remove(&id)) && self.pending_outputs.is_empty()
    }

    fn is_owner(&self, lock: &ext_session_lock_v1::ExtSessionLockV1) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|owner| owner.id() == lock.id())
    }
}

/// Snapshot of capture authorization. Invalid across every lock transition,
/// including lock followed immediately by unlock. Already submitted GPU work
/// cannot be revoked; this prevents queued work from starting after invalidation.
#[derive(Debug,Clone)]
pub struct CaptureTicket {
    epoch:std::sync::Arc<std::sync::atomic::AtomicU64>,
    generation:u64,
}
impl CaptureTicket {
    pub fn is_current(&self)->bool {
        self.epoch.load(std::sync::atomic::Ordering::Acquire)==self.generation
    }
}

#[derive(Debug, Clone)]
pub(super) struct SessionLockSurfaceData {
    pub(super) surface: wl_surface::WlSurface,
    /// False for surfaces created through a lock that was refused.
    active: bool,
}

/// The durable local lock can be claimed only by a connection opened by
/// this compositor's supervised, root-owned agent. Ordinary ext-session-lock
/// clients retain their existing policy outside a local lock request.
fn local_agent_peer(authority: &crate::lock_intent::LockAgentAuthority,
    client: &Client, display: &DisplayHandle) -> bool {
    let Ok(credentials) = client.get_credentials(display) else { return false; };
    let Ok(pid) = u32::try_from(credentials.pid) else { return false; };
    credentials.uid == unsafe { libc::geteuid() } && authority.authorizes(pid)
}

pub(super) fn register_session_lock_global(display: &DisplayHandle) {
    display
        .create_global::<CompositorState, ext_session_lock_manager_v1::ExtSessionLockManagerV1, _>(
            protocols::versions::EXT_SESSION_LOCK_MANAGER_V1,
            (),
        );
}

impl GlobalDispatch<ext_session_lock_manager_v1::ExtSessionLockManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ext_session_lock_manager_v1::ExtSessionLockManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl Dispatch<ext_session_lock_manager_v1::ExtSessionLockManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ext_session_lock_manager_v1::ExtSessionLockManagerV1,
        request: ext_session_lock_manager_v1::Request,
        _data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_session_lock_manager_v1::Request::Lock { id } => {
                let lock = data_init.init(id, ());
                if state.session_lock.local_requested && !local_agent_peer(&state.session_lock.agent_authority, client, dhandle) {
                    lock.finished();
                } else {
                    state.begin_session_lock(lock);
                }
            }
            ext_session_lock_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ext_session_lock_v1::ExtSessionLockV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ext_session_lock_v1::ExtSessionLockV1,
        request: ext_session_lock_v1::Request,
        _data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let owner = state.session_lock.is_owner(resource);
        match request {
            ext_session_lock_v1::Request::GetLockSurface {
                id,
                surface,
                output,
            } => {
                if !owner {
                    // A refused lock got `finished`; its surfaces stay inert.
                    data_init.init(
                        id,
                        SessionLockSurfaceData {
                            surface,
                            active: false,
                        },
                    );
                    return;
                }
                state.create_session_lock_surface(
                    client, dhandle, resource, id, surface, output, data_init,
                );
            }
            ext_session_lock_v1::Request::UnlockAndDestroy => {
                if !(owner && state.session_lock.locked_sent) {
                    state.post_protocol_error(
                        client,
                        resource,
                        ext_session_lock_v1::Error::InvalidUnlock,
                        "unlock_and_destroy before the locked event".to_string(),
                    );
                    return;
                }
                state.end_session_lock();
            }
            ext_session_lock_v1::Request::Destroy => {
                if owner && state.session_lock.locked_sent {
                    state.post_protocol_error(
                        client,
                        resource,
                        ext_session_lock_v1::Error::InvalidDestroy,
                        "a locked session must be ended with unlock_and_destroy".to_string(),
                    );
                    return;
                }
                if owner {
                    // Ordinary protocol requests may be cancelled before the
                    // locked event. A durable local request remains fail-closed.
                    if state.session_lock.local_requested {
                        state.abandon_session_lock();
                    } else {
                        state.end_session_lock();
                    }
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ext_session_lock_v1::ExtSessionLockV1,
        _data: &(),
    ) {
        if state.session_lock.is_owner(resource) {
            state.abandon_session_lock();
        }
    }
}

impl Dispatch<ext_session_lock_surface_v1::ExtSessionLockSurfaceV1, SessionLockSurfaceData>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
        request: ext_session_lock_surface_v1::Request,
        data: &SessionLockSurfaceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !data.active {
            return;
        }
        let surface_id = compositor_surface_id(&data.surface);
        match request {
            ext_session_lock_surface_v1::Request::AckConfigure { serial } => {
                if !state.ack_layer_surface_configure(surface_id, serial) {
                    state.post_protocol_error(
                        client,
                        resource,
                        ext_session_lock_surface_v1::Error::InvalidSerial,
                        format!("unknown lock-surface configure serial {serial}"),
                    );
                }
            }
            ext_session_lock_surface_v1::Request::Destroy => {
                state.destroy_session_lock_surface(surface_id, resource);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
        data: &SessionLockSurfaceData,
    ) {
        if data.active {
            state.destroy_session_lock_surface(compositor_surface_id(&data.surface), resource);
        }
    }
}

impl CompositorState {
    pub(super) fn begin_local_session_lock(&mut self) -> bool {
        if self.session_lock.hides_content() { return false; }
        self.vrr_owner_epochs.invalidate_all();
        self.session_lock.advance_generation();
        self.session_lock.phase = SessionLockPhase::Pending;
        self.session_lock.local_requested = true;
        self.start_lock_scenery(true);
        self.fail_screencopy_for_lock();
        for (_, pending) in self.astrea_screen_captures.drain() {
            pending.capture.failed("session_locked".to_string());
        }
        self.apply_session_lock_visibility();
        session_lock_debug_log(|| "durable local lock request accepted".to_string());
        true
    }

    fn begin_session_lock(&mut self, lock: ext_session_lock_v1::ExtSessionLockV1) {
        if self.session_lock.phase == SessionLockPhase::Locked {
            lock.finished();
            return;
        }
        let was_hidden = self.session_lock.hides_content();
        self.vrr_owner_epochs.invalidate_all();
        self.session_lock.advance_generation();
        self.session_lock.phase = SessionLockPhase::Locked;
        self.session_lock.owner = Some(lock);
        self.session_lock.locked_sent = false;
        self.session_lock.blank_after_batch = Some(self.next_frame_batch_id);
        self.session_lock.pending_outputs = self.logical_outputs.keys().copied().collect();
        self.fail_screencopy_for_lock();
        for (_,pending) in self.astrea_screen_captures.drain(){
            pending.capture.failed("session_locked".to_string());
        }
        session_lock_debug_log(|| format!("lock requested was_hidden={was_hidden}"));
        if !was_hidden {
            self.start_lock_scenery(true);
            self.apply_session_lock_visibility();
        } else {
            self.bump_keyboard_shortcut_inhibition_for_session_lock();
        }
        if self.logical_outputs.is_empty() {
            // Nothing can display unlocked content.
            self.send_session_locked();
        }
    }

    fn end_session_lock(&mut self) {
        self.vrr_owner_epochs.invalidate_all();
        self.session_lock.phase = SessionLockPhase::Unlocked;
        self.session_lock.local_requested = false;
        self.session_lock.owner = None;
        self.session_lock.locked_sent = false;
        self.session_lock.blank_after_batch = None;
        self.session_lock.pending_outputs.clear();
        self.session_lock.advance_generation();
        self.start_lock_scenery(false);
        session_lock_debug_log(|| "unlocked".to_string());
        self.apply_session_lock_visibility();
    }

    fn abandon_session_lock(&mut self) {
        self.vrr_owner_epochs.invalidate_all();
        self.session_lock.phase = SessionLockPhase::Abandoned;
        self.session_lock.owner = None;
        self.session_lock.locked_sent = false;
        self.session_lock.blank_after_batch = None;
        self.session_lock.pending_outputs.clear();
        self.session_lock.advance_generation();
        session_lock_debug_log(|| "lock client gone; session stays locked".to_string());
        self.bump_keyboard_shortcut_inhibition_for_session_lock();
    }

    fn bump_keyboard_shortcut_inhibition_for_session_lock(&mut self) {
        // The snapshot generation folds in the lock generation; the native
        // input runtime polls it, so nothing else needs to be notified.
        self.advance_render_generation(RenderGenerationCause::WindowMode);
    }

    fn start_lock_scenery(&mut self, locked: bool) {
        self.login_reveal.cancel();
        let now = std::time::Instant::now();
        let animate = self.animation_control.enabled();
        if locked {
            self.session_lock.scenery.begin(now, true, animate);
        } else {
            self.session_lock.scenery.begin_presented_unlock(now, animate,
                self.next_frame_batch_id, self.logical_outputs.keys().map(|id| id.get()));
        }
    }

    fn apply_session_lock_visibility(&mut self) {
        self.restore_physical_keyboard();
        self.close_workspace_overview();
        self.rebuild_active_scene_view();
        self.recompute_layer_keyboard_focus();
        if self.session_lock.hides_content() {
            let keyboard_allowed = self.keyboard_surface.as_ref().is_none_or(|surface| {
                self.session_lock_allows_input(compositor_surface_id(surface))
            });
            if !keyboard_allowed {
                self.clear_keyboard_focus();
            }
        } else if self.keyboard_surface.is_none()
            && let Some(focused) = self.focused_surface.clone().filter(Resource::is_alive)
        {
            self.ensure_keyboard_focus(&focused);
        }
        self.text_input_focus_changed();
        self.reconcile_idle_inhibition();
        self.refresh_pointer_focus_at_last_position();
        self.mark_astrea_toplevel_structure_dirty();
        self.advance_render_generation(RenderGenerationCause::WindowMode);
    }

    fn send_session_locked(&mut self) {
        if self.session_lock.phase != SessionLockPhase::Locked || self.session_lock.locked_sent {
            return;
        }
        if let Some(owner) = self
            .session_lock
            .owner
            .as_ref()
            .filter(|owner| owner.is_alive())
        {
            owner.locked();
            self.session_lock.locked_sent = true;
            self.session_lock.blank_after_batch = None;
        self.session_lock.pending_outputs.clear();
            session_lock_debug_log(|| "locked sent".to_string());
        }
    }

    /// Called for every frame batch that reached the screen.
    pub(in crate::compositor) fn note_session_lock_frame_presented(
        &mut self,
        batch_id: CompositorFrameBatchId,
        output: Option<OutputId>,
    ) {
        // The batch watermark excludes in-flight frames built before unlock
        // or before the final visual sample. Do not change lock authorization.
        if !self.session_lock.hides_content() && output.is_some_and(|output|
            self.session_lock.scenery.note_presented(std::time::Instant::now(),batch_id.get(),output.get())) {
            self.advance_render_generation(RenderGenerationCause::EffectBinding);
        }
        if self.session_lock.note_output_presented(batch_id.get(), output) {
            self.send_session_locked();
        }
    }

    pub(in crate::compositor) fn session_lock_output_added(&mut self, output: OutputId) {
        self.session_lock.scenery.output_added(output.get());
        if self.session_lock.blank_after_batch.is_some() {
            self.session_lock.pending_outputs.insert(output);
        }
    }

    pub(in crate::compositor) fn session_lock_output_removed(&mut self, output: OutputId) {
        if self.session_lock.scenery.output_removed(output.get()) {
            self.advance_render_generation(RenderGenerationCause::EffectBinding);
        }
        if self.session_lock.blank_after_batch.is_some()
            && self.session_lock.pending_outputs.remove(&output)
            && self.session_lock.pending_outputs.is_empty() {
            self.send_session_locked();
        }
    }

    /// While locked only lock surfaces are part of the scene; while unlocked
    /// lock surfaces are not. `None` leaves the decision to the normal policy.
    pub(in crate::compositor) fn session_lock_visibility_override(
        &self,
        root_surface_id: u32,
    ) -> Option<bool> {
        let is_lock_surface = self.is_session_lock_surface(root_surface_id);
        if self.session_lock.hides_content() {
            Some(is_lock_surface)
        } else if is_lock_surface {
            Some(false)
        } else {
            None
        }
    }

    pub(in crate::compositor) fn session_lock_allows_input(&self, surface_id: u32) -> bool {
        !self.session_lock.hides_content()
            || self.is_session_lock_surface(self.root_surface_id_for_surface(surface_id))
    }

    pub(in crate::compositor) fn is_session_lock_surface(&self, surface_id: u32) -> bool {
        self.layer_surfaces
            .get(&surface_id)
            .is_some_and(|role| role.resource.is_session_lock())
    }

    #[allow(clippy::too_many_arguments)]
    fn create_session_lock_surface(
        &mut self,
        client: &Client,
        dhandle: &DisplayHandle,
        lock: &ext_session_lock_v1::ExtSessionLockV1,
        id: New<ext_session_lock_surface_v1::ExtSessionLockSurfaceV1>,
        surface: wl_surface::WlSurface,
        output: wl_output::WlOutput,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let surface_id = compositor_surface_id(&surface);
        let output_id = self
            .output_resources
            .iter()
            .find(|binding| binding.resource.id() == output.id())
            .map(|binding| binding.output_id);
        if output_id.is_some()
            && self
                .layer_surfaces
                .values()
                .any(|role| role.resource.is_session_lock() && role.output == output_id)
        {
            self.post_protocol_error(
                client,
                lock,
                ext_session_lock_v1::Error::DuplicateOutput,
                "the output already has a lock surface".to_string(),
            );
            return;
        }
        if self.toplevel_surfaces.contains_key(&surface_id)
            || self.popup_surfaces.contains_key(&surface_id)
            || self.layer_surfaces.contains_key(&surface_id)
        {
            self.post_protocol_error(
                client,
                lock,
                ext_session_lock_v1::Error::Role,
                "wl_surface already has a role".to_string(),
            );
            return;
        }
        if let Err(error) = self.assign_surface_role(surface_id, SurfaceRole::LayerSurface) {
            self.post_protocol_error(
                client,
                lock,
                ext_session_lock_v1::Error::Role,
                error.message(),
            );
            return;
        }
        if self.current_surface_buffers.contains_key(&surface_id)
            || self
                .renderable_surfaces
                .iter()
                .any(|renderable| renderable.surface_id == surface_id)
        {
            self.rollback_surface_role_reservation(surface_id, SurfaceRole::LayerSurface);
            self.post_protocol_error(
                client,
                lock,
                ext_session_lock_v1::Error::AlreadyConstructed,
                "wl_surface already has committed content".to_string(),
            );
            return;
        }
        let resource = data_init.init(
            id,
            SessionLockSurfaceData {
                surface: surface.clone(),
                active: true,
            },
        );
        let client_pid = client
            .get_credentials(dhandle)
            .ok()
            .and_then(|credentials| u32::try_from(credentials.pid).ok())
            .filter(|pid| *pid != 0);
        self.register_session_lock_layer_surface(
            surface,
            LayerRoleResource::SessionLock(resource),
            client_pid,
            Some(output.id().protocol_id()),
            output_id,
        );
        self.adopt_current_surface_content_for_role(surface_id);
        session_lock_debug_log(|| format!("lock surface={surface_id} output={output_id:?}"));
    }

    fn destroy_session_lock_surface(
        &mut self,
        surface_id: u32,
        resource: &ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
    ) {
        let owned = self
            .layer_surfaces
            .get(&surface_id)
            .is_some_and(|role| role.resource.id() == resource.id());
        if owned {
            self.destroy_layer_surface_role(surface_id);
        }
    }

    /// Validates a wl_surface commit on a lock surface. Returns false after
    /// posting the protocol error.
    pub(in crate::compositor) fn validate_session_lock_commit(
        &mut self,
        client: &Client,
        surface_id: u32,
        attachment: Option<&PendingSurfaceAttachment>,
        surface_size: Option<BufferSize>,
    ) -> bool {
        let Some(role) = self.layer_surfaces.get(&surface_id) else {
            return true;
        };
        let LayerRoleResource::SessionLock(resource) = &role.resource else {
            return true;
        };
        let resource = resource.clone();
        let violation = match (role.acked_size, attachment) {
            (None, _) => Some((
                ext_session_lock_surface_v1::Error::CommitBeforeFirstAck,
                "lock surface committed before its first ack_configure".to_string(),
            )),
            (_, Some(PendingSurfaceAttachment::RemoveContent)) => Some((
                ext_session_lock_surface_v1::Error::NullBuffer,
                "lock surface committed with a null buffer".to_string(),
            )),
            (Some((width, height)), Some(PendingSurfaceAttachment::Buffer(_))) => surface_size
                .filter(|size| size.width != width || size.height != height)
                .map(|size| {
                    (
                        ext_session_lock_surface_v1::Error::DimensionsMismatch,
                        format!(
                            "lock surface is {}x{} but the acked configure was {width}x{height}",
                            size.width, size.height
                        ),
                    )
                }),
            (Some(_), None) => None,
        };
        match violation {
            Some((code, message)) => {
                self.post_protocol_error(client, &resource, code, message);
                false
            }
            None => true,
        }
    }
}

impl super::layer_shell::LayerSurfaceCommitState {
    pub(super) fn session_lock() -> Self {
        Self {
            layer: Layer::SessionLock,
            anchors: LayerAnchors {
                top: true,
                bottom: true,
                left: true,
                right: true,
            },
            size: LayerRequestedSize {
                width: 0,
                height: 0,
            },
            exclusive_zone: -1,
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            ..Self::default()
        }
    }
}

fn session_lock_debug_log(message: impl FnOnce() -> String) {
    if std::env::var_os("TYPHON_SESSION_LOCK_DEBUG").as_deref() == Some(std::ffi::OsStr::new("1")) {
        eprintln!("typhon session-lock: {}", message());
    }
}

#[cfg(test)]
mod barrier_tests {
    use super::*;
    #[test]
    fn confirmation_requires_new_frames_from_each_output() {
        let mut alloc=OutputIdAllocator::default();
        let a=alloc.allocate().unwrap();
        let b=alloc.allocate().unwrap();
        let mut state=SessionLockState{blank_after_batch:Some(5),pending_outputs:[a,b].into_iter().collect(),..Default::default()};
        assert!(!state.note_output_presented(5,Some(a)));
        assert!(!state.note_output_presented(6,None));
        assert!(!state.note_output_presented(6,Some(a)));
        assert!(!state.note_output_presented(7,Some(a)));
        assert!(state.note_output_presented(8,Some(b)));
    }
}

#[cfg(test)]
#[test]
fn capture_ticket_never_revives_after_lock_unlock() {
    let mut state=SessionLockState::default();
    let old=state.capture_ticket();
    assert!(old.is_current());
    state.advance_generation();
    assert!(!old.is_current());
    state.advance_generation();
    assert!(!old.is_current());
    assert!(state.capture_ticket().is_current());
}
