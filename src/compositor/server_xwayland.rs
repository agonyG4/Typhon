use super::*;
use crate::xwayland::trace::{self, TraceCategory, TraceFields};
use crate::xwayland::xwm::XwmAssociationEvent;

impl OwnCompositorServer {
    pub fn xwayland_proxy_selection_snapshot(
        &self,
        kind: crate::xwayland::XwaylandSelectionKind,
    ) -> crate::xwayland::XwaylandProxySelectionSnapshot {
        let selection_kind = match kind {
            crate::xwayland::XwaylandSelectionKind::Clipboard => {
                crate::compositor::SelectionKind::Clipboard
            }
            crate::xwayland::XwaylandSelectionKind::Primary => {
                crate::compositor::SelectionKind::Primary
            }
        };
        self.state
            .selection_state
            .xwayland_proxy_selection_snapshot(selection_kind)
    }

    pub fn apply_xwayland_selection_event(
        &mut self,
        event: crate::xwayland::XwaylandSelectionEvent,
    ) {
        self.state.apply_xwayland_selection_event(event);
    }

    pub fn take_xwayland_selection_data_requests(
        &mut self,
    ) -> Vec<crate::xwayland::XwaylandSelectionDataRequest> {
        self.state
            .xwayland_selection_data_requests
            .drain(..)
            .collect()
    }

    /// Transfer only payload requests that still name the canonical active
    /// XWayland-origin drag. Stale request sinks are dropped here.
    pub fn take_xwayland_dnd_data_requests(
        &mut self,
    ) -> Vec<crate::xwayland::XwaylandDndDataRequest> {
        let current_offer = self
            .state
            .active_drag
            .as_ref()
            .and_then(|drag| drag.origin.xwayland_offer())
            .map(crate::xwayland::XwaylandDndOffer::id)
            .filter(|offer_id| {
                self.state
                    .xwayland
                    .client_identity
                    .as_ref()
                    .is_some_and(|identity| identity.generation == offer_id.generation())
            });
        self.state
            .xwayland_dnd_data_requests
            .drain(..)
            .filter(|request| Some(request.offer_id) == current_offer)
            .collect()
    }

    /// Serve one XdndSelection MIME read only for the exact live or
    /// terminal-pending Wayland drag and its current X11 target. An X
    /// selection request is data demand; XDND Status remains the target's
    /// acceptance signal.
    pub fn request_xwayland_dnd_source_data(
        &mut self,
        request: crate::xwayland::XwaylandDndSourceDataRequest,
    ) -> bool {
        self.state.request_xwayland_dnd_source_data(request)
    }

    /// Start the canonical drag for a validated XWayland XDND offer.
    pub fn begin_xwayland_dnd(&mut self, offer: crate::xwayland::XwaylandDndOffer) -> bool {
        self.state.begin_xwayland_drag_session(offer)
    }

    pub fn apply_xwayland_dnd_incoming_event(
        &mut self,
        event: crate::xwayland::XwaylandDndIncomingEvent,
    ) -> bool {
        match event {
            crate::xwayland::XwaylandDndIncomingEvent::Begin {
                offer,
                position_id,
                x,
                y,
                requested_action: _,
                x_timestamp: _,
            } => {
                let offer_id = offer.id();
                let source_actions = offer.source_actions().to_vec();
                if !self.state.begin_xwayland_drag_session(offer) {
                    return false;
                }
                self.state
                    .apply_incoming_xwayland_position(offer_id, position_id, source_actions, x, y)
                    .is_some()
            }
            crate::xwayland::XwaylandDndIncomingEvent::Position {
                offer_id,
                position_id,
                x,
                y,
                requested_action: _,
                source_actions,
                x_timestamp: _,
            } => self
                .state
                .apply_incoming_xwayland_position(offer_id, position_id, source_actions, x, y)
                .is_some(),
            crate::xwayland::XwaylandDndIncomingEvent::Leave { offer_id } => {
                self.state.cancel_xwayland_drag(offer_id)
            }
            crate::xwayland::XwaylandDndIncomingEvent::Drop { offer_id } => {
                self.drop_xwayland_dnd(offer_id)
            }
            crate::xwayland::XwaylandDndIncomingEvent::CancelAfterDrop { offer_id } => {
                self.finish_xwayland_dnd(offer_id, false) || self.cancel_xwayland_dnd(offer_id)
            }
        }
    }

    /// Apply a terminal event only to the exact current XWayland-origin drag.
    pub fn drop_xwayland_dnd(&mut self, offer_id: crate::xwayland::XwaylandDndOfferId) -> bool {
        self.state.drop_xwayland_drag(offer_id)
    }

    pub fn finish_xwayland_dnd(
        &mut self,
        offer_id: crate::xwayland::XwaylandDndOfferId,
        accepted: bool,
    ) -> bool {
        self.state.finish_xwayland_drag(offer_id, accepted)
    }

    pub fn cancel_xwayland_dnd(&mut self, offer_id: crate::xwayland::XwaylandDndOfferId) -> bool {
        self.state.cancel_xwayland_drag(offer_id)
    }

    /// Apply a semantic status from the exact current X11 target. This updates
    /// canonical acceptance/action state without emitting XDND wire messages.
    pub fn update_xwayland_dnd_target_status(
        &mut self,
        session_id: crate::xwayland::CanonicalDndSessionId,
        target: X11WindowHandle,
        accepted: bool,
        action: Option<crate::xwayland::XwaylandDndAction>,
    ) -> bool {
        self.state
            .update_xwayland_drag_target_status(session_id, target, accepted, action)
    }

    /// Finish or reject a drag only for the exact current X11 target and
    /// canonical session identity.
    pub fn finish_xwayland_dnd_target(
        &mut self,
        session_id: crate::xwayland::CanonicalDndSessionId,
        target: X11WindowHandle,
        accepted: bool,
        final_action: Option<crate::xwayland::XwaylandDndAction>,
    ) -> bool {
        self.state
            .finish_xwayland_drag_target(session_id, target, accepted, final_action)
    }

    pub fn cancel_xwayland_dnd_target(
        &mut self,
        session_id: crate::xwayland::CanonicalDndSessionId,
        target: X11WindowHandle,
    ) -> bool {
        self.state.cancel_xwayland_drag_target(session_id, target)
    }

    /// Drain ordered, bounded semantic transitions for the future XWM adapter.
    pub fn take_xwayland_dnd_transitions(&mut self) -> Vec<crate::xwayland::XwaylandDndTransition> {
        self.state.take_xwayland_dnd_transitions()
    }

    /// Revalidate a prepared proxy's exact canonical source before handing its
    /// blocking destination FD to that source.
    pub fn request_xwayland_proxy_selection_data(
        &mut self,
        proxy_id: crate::xwayland::XwaylandProxySelectionId,
        mime_type: String,
        fd: std::os::fd::OwnedFd,
    ) -> bool {
        self.state
            .request_xwayland_proxy_selection_data(proxy_id, mime_type, fd)
    }

    pub fn insert_xwayland_client(
        &mut self,
        stream: std::os::unix::net::UnixStream,
        generation: XwaylandGeneration,
    ) -> io::Result<XwaylandClientIdentity> {
        let mut handle = self.display.handle();
        let client = handle.insert_client(
            stream,
            Arc::new(TyphonClientData {
                disconnected_clients: self.disconnected_clients.clone(),
                client_pids: self.client_pids.clone(),
                security_context: None,
            }),
        )?;
        let identity = XwaylandClientIdentity {
            client_id: client.id(),
            generation,
        };
        if let Ok(mut active) = self.xwayland_global_data.active.lock() {
            *active = Some(identity.clone());
        }
        self.state.xwayland.client_identity = Some(identity.clone());
        Ok(identity)
    }

    pub fn revoke_xwayland_generation(&mut self, generation: XwaylandGeneration) {
        let revoke = self
            .xwayland_global_data
            .active
            .lock()
            .ok()
            .is_some_and(|active| {
                active
                    .as_ref()
                    .is_some_and(|identity| identity.generation == generation)
            });
        if revoke {
            if let Ok(mut active) = self.xwayland_global_data.active.lock() {
                *active = None;
            }
            if self
                .state
                .xwayland
                .client_identity
                .as_ref()
                .is_some_and(|identity| identity.generation == generation)
            {
                self.state.xwayland.client_identity = None;
            }
            self.state.clear_xwayland_generation(generation);
        }
    }

    pub fn take_xwayland_shell_bind_events(&mut self) -> Vec<XwaylandClientIdentity> {
        self.xwayland_global_data
            .bind_events
            .lock()
            .map(|mut events| std::mem::take(&mut *events))
            .unwrap_or_default()
    }

    pub fn take_xwayland_client_disconnect_events(&mut self) -> Vec<XwaylandClientIdentity> {
        std::mem::take(&mut self.xwayland_disconnects)
    }

    pub fn take_xwayland_association_events(&mut self) -> Vec<XwaylandAssociationEvent> {
        self.state.take_xwayland_association_events()
    }

    pub fn apply_xwayland_association_event(&mut self, event: XwmAssociationEvent) {
        match event {
            XwmAssociationEvent::Associated {
                generation,
                window,
                surface_id,
            } => {
                if window.generation() != generation {
                    return;
                }
                if !self.state.can_attach_x11_surface(window, surface_id) {
                    return;
                }
                let old_surface_id = self
                    .state
                    .window_id_for_x11_handle(window)
                    .and_then(|window_id| self.state.window(window_id))
                    .and_then(|desktop_window| desktop_window.x11_surface_id);
                let was_focused = self
                    .state
                    .window_id_for_x11_handle(window)
                    .is_some_and(|window_id| self.state.focused_window_id == Some(window_id));
                if let Some(old_surface_id) = old_surface_id
                    && old_surface_id != surface_id
                {
                    self.state
                        .transfer_xwayland_visual_state_for_attachment_replacement(
                            old_surface_id,
                            surface_id,
                        );
                    self.state.retire_xwayland_attachment(old_surface_id);
                }
                let Ok(replaced_surface_id) = self.state.attach_x11_surface(window, surface_id)
                else {
                    return;
                };
                trace::emit_category(
                    TraceCategory::Lifecycle,
                    "xwayland_surface_attached",
                    || {
                        TraceFields::new()
                            .field("source", "compositor")
                            .field("xid", window.xid())
                            .field("generation", generation.get())
                            .optional("old_surface_id", replaced_surface_id)
                            .field("surface_id", surface_id)
                            .field("replacement", replaced_surface_id.is_some())
                            .field(
                                "teardown_reason",
                                if replaced_surface_id.is_some() {
                                    "attachment_replacement"
                                } else {
                                    "association_committed"
                                },
                            )
                    },
                );
                let _ = self
                    .state
                    .adopt_current_xwayland_surface_content(surface_id);
                self.state
                    .complete_pending_xwayland_restore_for_surface(surface_id);
                if was_focused && let Some(surface) = self.state.surface_resource_by_id(surface_id)
                {
                    self.state.focus_surface(surface);
                }
                self.state.complete_pending_x11_activation(window);
                self.state.refresh_pointer_focus_at_last_position();
            }
            XwmAssociationEvent::Removed {
                generation,
                window,
                surface_id,
            } => {
                if window.generation() != generation
                    || self.state.window_id_for_surface(surface_id).is_none()
                {
                    return;
                }
                self.state.retire_xwayland_attachment(surface_id);
                self.state.detach_x11_surface(surface_id);
                self.state.refresh_pointer_focus_at_last_position();
                trace::emit_category(
                    TraceCategory::Lifecycle,
                    "xwayland_surface_detached",
                    || {
                        TraceFields::new()
                            .field("source", "compositor")
                            .field("xid", window.xid())
                            .field("generation", generation.get())
                            .field("surface_id", surface_id)
                            .field("replacement", false)
                            .field("teardown_reason", "wayland_association_removed")
                    },
                );
            }
        }
    }

    pub fn take_xwayland_buffer_ready_events(
        &mut self,
    ) -> Vec<crate::compositor::XwaylandSurfaceCommitObserved> {
        self.state.take_xwayland_buffer_ready_events()
    }

    pub fn take_xwayland_buffer_level_events(&mut self) -> Vec<(XwaylandGeneration, u32)> {
        self.state.take_xwayland_buffer_level_events()
    }

    pub(crate) fn xwayland_resize_commit_floor(
        &self,
        handle: X11WindowHandle,
    ) -> Option<(
        std::num::NonZeroU64,
        crate::compositor::SurfaceCommitSequence,
    )> {
        self.state.xwayland_resize_commit_floor(handle)
    }

    #[cfg(test)]
    pub(crate) fn current_surface_buffer_id(&self, surface_id: u32) -> Option<BufferId> {
        self.state
            .current_surface_buffers
            .get(&surface_id)
            .map(|buffer| buffer.buffer_id())
    }

    pub(crate) fn remove_x11_desktop_window(&mut self, handle: X11WindowHandle) -> bool {
        let Some(window_id) = self.state.window_id_for_x11_handle(handle) else {
            return false;
        };
        let was_focused = self.state.focused_window_id == Some(window_id);
        let parent_id = self
            .state
            .window(window_id)
            .and_then(|window| window.relationships.transient_for);
        let root_surface_id = self
            .state
            .window(window_id)
            .map(|window| window.root_surface_id);
        let prepared_window_exit = root_surface_id
            .is_some_and(|root_surface_id| self.state.prepare_window_exit(root_surface_id));
        if let Some(root_surface_id) = root_surface_id {
            let _ = self
                .state
                .withdraw_xwayland_surface_content(root_surface_id);
        }
        let location = self
            .state
            .window(window_id)
            .and_then(|window| window.management)
            .map(|management| management.location());
        let removed = self.state.remove_desktop_window(window_id).is_some();
        if removed && was_focused {
            self.state.focused_window_id = None;
            self.state.focused_surface = None;
            self.state.clear_keyboard_focus();
            if let Some(parent_id) = parent_id {
                if matches!(
                    self.state
                        .focus_desktop_window(parent_id, WindowFocusReason::ShellActivation),
                    WindowFocusOutcome::Unavailable
                ) {
                    let _ = self.state.focus_topmost_renderable_toplevel();
                }
            } else {
                let _ = self.state.focus_topmost_renderable_toplevel();
            }
        }
        if let Some(root_surface_id) = root_surface_id
            && prepared_window_exit
        {
            if removed {
                let _ = self.state.activate_prepared_window_exit(root_surface_id);
            } else {
                self.state.discard_prepared_window_exit(root_surface_id);
            }
        }
        if removed {
            self.state.leave_special_workspace_if_emptied(location);
        }
        removed
    }

    pub(crate) fn sync_xwayland_client_lists(&self) -> XwmCommand {
        let (client_list, stacking) = self.state.x11_client_lists();
        XwmCommand::SyncClientLists {
            client_list,
            stacking,
        }
    }

    pub(crate) fn restack_xwayland_windows(&self) -> XwmCommand {
        let (client_list, stacking) = self.state.x11_client_lists();
        XwmCommand::RestackExact {
            order: self.state.x11_stack_handles(),
            client_list,
            stacking,
        }
    }
}
