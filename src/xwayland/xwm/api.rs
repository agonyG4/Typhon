use super::*;
use crate::xwayland::trace::{self, TraceFields};
use x11rb::connection::Connection;

impl Xwm {
    pub(crate) fn submit_proxy_selection_snapshots(
        &mut self,
        snapshots: impl IntoIterator<Item = crate::xwayland::XwaylandProxySelectionSnapshot>,
    ) -> Result<(), XwmError> {
        selection_wire::submit_proxy_selection_snapshots(self, snapshots)
    }

    pub(crate) fn submit_dnd_transitions(
        &mut self,
        transitions: impl IntoIterator<Item = crate::xwayland::XwaylandDndTransition>,
        now_ns: u64,
    ) -> Result<(), XwmError> {
        super::data_bridge::dnd::apply_transitions(self, transitions, now_ns)
    }

    pub(crate) fn take_dnd_feedback(&mut self) -> Vec<crate::xwayland::XwaylandDndFeedback> {
        super::data_bridge::dnd::take_feedback(self)
    }

    pub(crate) fn take_incoming_dnd_events(
        &mut self,
    ) -> Vec<crate::xwayland::XwaylandDndIncomingEvent> {
        self.data_bridge.dnd_incoming.take_events()
    }

    pub(crate) fn resolve_incoming_dnd_drop(
        &mut self,
        offer_id: crate::xwayland::XwaylandDndOfferId,
        accepted: bool,
        now_ns: u64,
    ) -> Result<(), XwmError> {
        super::data_bridge::dnd_incoming::resolve_drop(self, offer_id, accepted, now_ns)?;
        self.connection.flush().map_err(XwmError::Connection)
    }

    pub(crate) fn resolve_incoming_dnd_cancel_after_drop(
        &mut self,
        offer_id: crate::xwayland::XwaylandDndOfferId,
        cancelled: bool,
    ) -> Result<(), XwmError> {
        super::data_bridge::dnd_incoming::resolve_cancel_after_drop(self, offer_id, cancelled)?;
        self.connection.flush().map_err(XwmError::Connection)
    }

    pub(crate) fn handle_dnd_deadline(&mut self, now_ns: u64) -> Result<(), XwmError> {
        super::data_bridge::dnd::handle_deadline(self, now_ns)
    }

    pub(crate) fn take_dnd_source_data_requests(
        &mut self,
    ) -> Vec<crate::xwayland::XwaylandDndSourceDataRequest> {
        super::dnd_outgoing::take_requests(self)
    }

    pub(crate) fn resolve_dnd_source_data_requests(
        &mut self,
        results: impl IntoIterator<Item = (crate::xwayland::XwaylandDndSourceTransferId, bool)>,
        now_ns: u64,
    ) -> Result<bool, XwmError> {
        super::dnd_outgoing::resolve_requests(self, results, now_ns)
    }

    pub(crate) fn dnd_source_interests(
        &self,
    ) -> Vec<(
        crate::xwayland::XwaylandDndSourceTransferId,
        std::os::fd::RawFd,
    )> {
        super::dnd_outgoing::source_interests(self)
    }

    pub(crate) fn bind_dnd_source_reactor_token(
        &mut self,
        id: crate::xwayland::XwaylandDndSourceTransferId,
        fd: std::os::fd::RawFd,
        token: Option<u64>,
    ) {
        super::dnd_outgoing::bind_reactor_token(self, id, fd, token);
    }

    pub(crate) fn handle_dnd_source_ready(
        &mut self,
        id: crate::xwayland::XwaylandDndSourceTransferId,
        generation: XwaylandGeneration,
        token: u64,
        now_ns: u64,
    ) -> Result<bool, XwmError> {
        super::dnd_outgoing::handle_source_ready(self, id, generation, token, now_ns)
    }

    pub(crate) fn next_deadline_ns(&self) -> Option<u64> {
        self.next_resize_sync_deadline_ns()
            .into_iter()
            .chain(self.next_focus_deadline_ns())
            .chain(self.next_adoption_deadline_ns())
            .chain(self.data_bridge.selection_payloads.next_deadline_ns())
            .chain(selection_proxy::next_deadline_ns(self))
            .chain(self.data_bridge.selection_outgoing.next_deadline_ns())
            .chain(self.data_bridge.dnd.next_deadline_ns())
            .chain(super::data_bridge::dnd_incoming::next_deadline_ns(self))
            .chain(self.data_bridge.dnd_outgoing.next_deadline_ns())
            .min()
    }

    pub(crate) fn next_resize_sync_deadline_ns(&self) -> Option<u64> {
        self.resize_sync.next_deadline_ns()
    }

    pub(crate) fn next_focus_deadline_ns(&self) -> Option<u64> {
        self.focus.next_focus_deadline_ns()
    }

    pub(crate) fn handle_deadlines(&mut self, now_ns: u64) -> XwmDeadlineOutcome {
        let adoption_timeout_summary = self.collect_adoption_expirations(now_ns);
        for sequence in self.data_bridge.selection_payloads.expire_deadlines(now_ns) {
            self.connection.discard_reply(
                sequence,
                RequestKind::HasResponse,
                DiscardMode::DiscardReply,
            );
        }
        if let Err(error) = selection_outgoing::expire_deadlines(self, now_ns) {
            return XwmDeadlineOutcome {
                adoption_timeout_summary,
                adoption_metrics: self.adoption_metrics(),
                error: Some(error),
            };
        }
        if let Err(error) = self.handle_dnd_deadline(now_ns) {
            return XwmDeadlineOutcome {
                adoption_timeout_summary,
                adoption_metrics: self.adoption_metrics(),
                error: Some(error),
            };
        }
        if let Err(error) = super::dnd_outgoing::expire_deadlines(self, now_ns) {
            return XwmDeadlineOutcome {
                adoption_timeout_summary,
                adoption_metrics: self.adoption_metrics(),
                error: Some(error),
            };
        }
        let expired_proxy_replies = match selection_proxy::expire_deadlines(self, now_ns) {
            Ok(sequences) => sequences,
            Err(error) => {
                return XwmDeadlineOutcome {
                    adoption_timeout_summary,
                    adoption_metrics: self.adoption_metrics(),
                    error: Some(error),
                };
            }
        };
        for sequence in expired_proxy_replies {
            self.connection.discard_reply(
                sequence,
                RequestKind::HasResponse,
                DiscardMode::DiscardReply,
            );
        }
        let resize_error = self.handle_resize_sync_deadline(now_ns).err();
        let focus_error = self.handle_focus_deadline(now_ns).err();
        XwmDeadlineOutcome {
            adoption_timeout_summary,
            adoption_metrics: self.adoption_metrics(),
            error: resize_error.or(focus_error),
        }
    }

    #[cfg(test)]
    pub(crate) fn install_focus_fixture_for_tests(
        &mut self,
        xid: u32,
        issued_at_ns: u64,
    ) -> focus::FocusTransitionId {
        let handle = X11WindowHandle::new(self.generation, xid);
        self.register_snapshot(X11WindowSnapshot {
            handle,
            surface_id: 1,
            kind: DesktopWindowKind::Managed,
            window_types: X11WindowTypes::default(),
            decoration_hints: Default::default(),
            override_redirect: false,
            geometry: X11Geometry {
                width: 640,
                height: 480,
                ..X11Geometry::default()
            },
            metadata: WindowMetadata::default(),
            constraints: WindowConstraints::default(),
            state: X11PublishedState::default(),
            transient_for: None,
            supports_delete: false,
            supports_take_focus: true,
            accepts_input: Some(true),
            window_role: None,
            startup_id: None,
            user_time: None,
            urgency: false,
            supports_sync_request: false,
            sync_counter: None,
        })
        .expect("install XWM focus fixture snapshot");
        let transition = self.note_focus_command(Some(handle), focus::FocusModel::Input, 1);
        self.focus.note_focus_request_issued_at_for_tests(
            transition,
            Some(1),
            true,
            false,
            issued_at_ns,
        );
        transition
    }

    #[cfg(test)]
    pub(crate) fn confirm_focus_for_tests(&mut self, xid: u32, sequence: u16) {
        self.focus.note_focus_in_event_with_root(
            self.generation,
            Some(self.root),
            xid,
            sequence,
            0,
            0,
        );
    }

    #[cfg(test)]
    pub(crate) fn destroy_focus_target_for_tests(&mut self, xid: u32) {
        self.note_focus_destroyed(xid);
    }

    pub fn note_x11_surface_serial(
        &mut self,
        handle: X11WindowHandle,
        serial_lo: u32,
        serial_hi: u32,
    ) -> Result<(), XwmError> {
        if handle.generation() != self.generation {
            return Err(XwmError::StaleGeneration);
        }
        let Some(serial) = crate::xwayland::serial_from_parts(serial_lo, serial_hi) else {
            return Err(XwmError::Association(
                SurfaceAssociationJoinError::InvalidSerial,
            ));
        };
        let map_serial = self
            .windows
            .get(handle)
            .map(|record| record.map_serial)
            .unwrap_or_default();
        trace::emit("association_x11_serial_observed", || {
            TraceFields::new()
                .field("source", "x11")
                .field("xid", handle.xid())
                .field("association_serial", serial.get())
                .field("map_serial", map_serial)
                .field("surface_id", "pending")
        });
        let deadline = crate::native::event_loop::monotonic_now_ns()
            .unwrap_or_default()
            .saturating_add(adoption::ADOPTION_TIMEOUT_NS);
        self.adoption
            .observe(handle, adoption::AdoptionWait::SerialPair, deadline);
        self.association
            .note_x11_serial_for_map(handle, serial, map_serial)
            .map_err(XwmError::Association)?;
        self.sync_completed_associations();
        Ok(())
    }

    pub fn ingest_wayland_association(
        &mut self,
        event: XwaylandAssociationEvent,
    ) -> Result<(), XwmError> {
        let generation = match event {
            XwaylandAssociationEvent::Committed { generation, .. }
            | XwaylandAssociationEvent::Removed { generation, .. } => generation,
        };
        if generation != self.generation {
            return Err(XwmError::StaleGeneration);
        }
        match event {
            XwaylandAssociationEvent::Committed {
                generation,
                serial,
                surface_id,
            } => {
                trace::emit("association_wayland_committed", || {
                    TraceFields::new()
                        .field("source", "wayland")
                        .field("generation", generation.get())
                        .field("association_serial", serial.get())
                        .field("surface_id", surface_id)
                });
                self.association
                    .commit_wayland(generation, serial, surface_id)
                    .map_err(XwmError::Association)?;
            }
            XwaylandAssociationEvent::Removed { surface_id, .. } => {
                trace::emit("association_wayland_removed", || {
                    TraceFields::new()
                        .field("source", "wayland")
                        .field("surface_id", surface_id)
                });
                let owner = self
                    .association
                    .completed
                    .iter()
                    .find_map(|(handle, association)| {
                        (association.surface_id == surface_id).then_some(*handle)
                    });
                let removed_association =
                    owner.and_then(|handle| self.association.completed.get(&handle).copied());
                self.association.remove_wayland_surface(surface_id);
                self.clear_surface_buffer_ready(surface_id);
                if let Some(handle) = owner {
                    let preserve_identity = self.windows.get(handle).is_some_and(|record| {
                        record.lifecycle == X11WindowLifecycle::Iconic
                            || removed_association.is_some_and(|association| {
                                record.map_serial > association.map_serial
                            })
                    });
                    let cleared = self
                        .windows
                        .clear_association(handle, surface_id, preserve_identity)
                        .map_err(XwmError::InvalidCommand)?;
                    if cleared {
                        self.clear_configure_timeline(handle);
                    }
                    if cleared && !preserve_identity {
                        self.outgoing_events
                            .push_back(XwmEvent::WindowWithdrawn(handle));
                    }
                }
            }
        }
        self.sync_completed_associations();
        Ok(())
    }

    pub fn remove_x11_association(&mut self, handle: X11WindowHandle) -> Result<(), XwmError> {
        if handle.generation() != self.generation {
            return Err(XwmError::StaleGeneration);
        }
        self.association.remove_x11_window(handle);
        Ok(())
    }

    pub fn take_association_events(&mut self) -> Vec<XwmAssociationEvent> {
        self.association.take_events()
    }

    pub fn set_window_lifecycle(
        &mut self,
        handle: X11WindowHandle,
        lifecycle: X11WindowLifecycle,
    ) -> Result<(), XwmError> {
        if handle.generation() != self.generation {
            return Err(XwmError::StaleGeneration);
        }
        if !self.windows.contains(handle) {
            return Err(XwmError::InvalidCommand("unknown X11 window"));
        }
        self.windows
            .get_mut(handle)
            .expect("validated X11 window")
            .lifecycle = lifecycle;
        Ok(())
    }

    pub fn drain_events(&mut self, budget: usize) -> Result<XwmDrain, XwmError> {
        self.drain_events_impl(budget, None)
    }

    // Keep a soft CPU-time budget on the native compositor's reactor path.
    // Check between small rounds, not between individual protocol operations.
    pub(crate) fn drain_events_for_frame(
        &mut self,
        budget: usize,
        time_budget: std::time::Duration,
    ) -> Result<XwmDrain, XwmError> {
        self.drain_events_impl(budget, Some((std::time::Instant::now(), time_budget)))
    }

    fn drain_events_impl(
        &mut self,
        budget: usize,
        time_budget: Option<(std::time::Instant, std::time::Duration)>,
    ) -> Result<XwmDrain, XwmError> {
        let budget = budget.min(XWM_EVENT_BUDGET);
        let quantum = if time_budget.is_some() { 16 } else { budget };
        let mut events_processed = 0;
        let mut replies_processed = 0;
        let mut selection_replies_processed = 0;
        let mut events_quiescent = budget != 0;
        let mut property_replies_quiescent = budget != 0;
        let mut selection_replies_quiescent = budget != 0;
        let mut payload_replies_quiescent = budget != 0;
        let mut proxy_replies_quiescent = budget != 0;
        let mut budget_exhausted = false;
        loop {
            let event_budget = budget.saturating_sub(events_processed).min(quantum);
            let event_drain = if event_budget == 0 {
                events_quiescent = false;
                budget_exhausted = budget_exhausted || budget != 0;
                None
            } else {
                let drain = events::drain(self, event_budget)?;
                events_processed = events_processed.saturating_add(drain.processed);
                events_quiescent &= drain.events_quiescent;
                budget_exhausted |= drain.budget_exhausted;
                self.poll_root_event_mask()?;
                Some(drain)
            };
            let reply_budget = budget.saturating_sub(replies_processed).min(quantum);
            let reply_drain = if reply_budget == 0 {
                property_replies_quiescent = false;
                budget_exhausted = budget_exhausted || budget != 0;
                None
            } else {
                let drain = properties::poll_replies(self, reply_budget)?;
                replies_processed = replies_processed.saturating_add(drain.processed);
                property_replies_quiescent &= drain.quiescent;
                budget_exhausted |= drain.budget_exhausted;
                Some(drain)
            };
            let selection_budget = budget
                .saturating_sub(selection_replies_processed)
                .min(quantum);
            let selection_reply_drain = if selection_budget == 0 {
                selection_replies_quiescent = false;
                budget_exhausted = budget_exhausted || budget != 0;
                None
            } else {
                let drain = super::selection_wire::poll_replies(self, selection_budget)?;
                selection_replies_processed =
                    selection_replies_processed.saturating_add(drain.processed);
                selection_replies_quiescent &= drain.quiescent;
                budget_exhausted |= drain.budget_exhausted;
                Some(drain)
            };
            let payload_budget = budget
                .saturating_sub(selection_replies_processed)
                .min(quantum);
            let payload_reply_drain = if payload_budget == 0 {
                payload_replies_quiescent = false;
                budget_exhausted = budget_exhausted || budget != 0;
                None
            } else {
                let drain = super::selection_payload::poll_replies(
                    self,
                    payload_budget,
                    crate::native::event_loop::monotonic_now_ns().unwrap_or_default(),
                )?;
                selection_replies_processed =
                    selection_replies_processed.saturating_add(drain.processed);
                payload_replies_quiescent &= drain.quiescent;
                budget_exhausted |= drain.budget_exhausted;
                Some(drain)
            };
            let proxy_budget = budget
                .saturating_sub(selection_replies_processed)
                .min(quantum);
            let proxy_reply_drain = if proxy_budget == 0 {
                proxy_replies_quiescent = false;
                budget_exhausted = budget_exhausted || budget != 0;
                None
            } else {
                let drain = selection_proxy::poll_replies(
                    self,
                    proxy_budget,
                    crate::native::event_loop::monotonic_now_ns().unwrap_or_default(),
                )?;
                selection_replies_processed =
                    selection_replies_processed.saturating_add(drain.processed);
                proxy_replies_quiescent &= drain.quiescent;
                budget_exhausted |= drain.budget_exhausted;
                Some(drain)
            };
            let dnd_budget = budget
                .saturating_sub(selection_replies_processed)
                .min(quantum);
            let dnd_reply_drain = if dnd_budget == 0 {
                selection_replies_quiescent = false;
                budget_exhausted = budget_exhausted || budget != 0;
                None
            } else {
                let processed = super::data_bridge::dnd::poll_replies(
                    self,
                    dnd_budget,
                    crate::native::event_loop::monotonic_now_ns().unwrap_or_default(),
                )?;
                let incoming_processed = super::data_bridge::dnd_incoming::poll_replies(
                    self,
                    dnd_budget.saturating_sub(processed),
                    crate::native::event_loop::monotonic_now_ns().unwrap_or_default(),
                )?;
                let total = processed.saturating_add(incoming_processed);
                selection_replies_processed = selection_replies_processed.saturating_add(total);
                Some(total)
            };
            if event_drain.is_none_or(|drain| drain.processed == 0)
                && reply_drain.is_none_or(|drain| drain.processed == 0)
                && selection_reply_drain.is_none_or(|drain| drain.processed == 0)
                && payload_reply_drain.is_none_or(|drain| drain.processed == 0)
                && proxy_reply_drain.is_none_or(|drain| drain.processed == 0)
                && dnd_reply_drain.is_none_or(|processed| processed == 0)
            {
                break;
            }
            if time_budget.is_some_and(|(started, limit)| started.elapsed() >= limit) {
                budget_exhausted = true;
                events_quiescent = false;
                property_replies_quiescent = false;
                selection_replies_quiescent = false;
                break;
            }
        }
        let quiescent = events_quiescent
            && property_replies_quiescent
            && selection_replies_quiescent
            && payload_replies_quiescent
            && proxy_replies_quiescent;
        if quiescent {
            self.reconcile_override_redirect_stack()?;
        }
        Ok(XwmDrain {
            processed: events_processed
                .saturating_add(replies_processed)
                .saturating_add(selection_replies_processed),
            budget_exhausted,
            events_processed,
            property_replies_processed: replies_processed,
            selection_replies_processed,
            events_quiescent,
            property_replies_quiescent,
            selection_replies_quiescent,
            quiescent,
        })
    }

    pub fn execute(&mut self, command: XwmCommand) -> Result<XwmCommandOutcome, XwmError> {
        commands::execute(self, command)
    }

    pub fn flush(&self) -> Result<(), XwmError> {
        commands::flush(self)?;
        let _ = self.flush_output()?;
        Ok(())
    }

    pub fn take_events(&mut self) -> impl Iterator<Item = XwmEvent> + '_ {
        self.outgoing_events.drain(..)
    }

    pub fn take_selection_events(&mut self) -> Vec<crate::xwayland::XwaylandSelectionEvent> {
        self.data_bridge.selection_wire.take_selection_events()
    }

    pub(crate) fn take_selection_events_for_retirement(
        &mut self,
    ) -> Vec<crate::xwayland::XwaylandSelectionEvent> {
        self.data_bridge
            .selection_wire
            .take_selection_events_for_retirement()
    }

    #[cfg(test)]
    pub(crate) fn seed_external_selection_offer_for_tests(
        &mut self,
        kind: crate::xwayland::XwaylandSelectionKind,
        revision: u64,
    ) -> crate::xwayland::XwaylandSelectionOffer {
        self.data_bridge
            .selection_wire
            .seed_external_offer_for_tests(self.generation, kind, revision)
    }

    #[cfg(test)]
    pub(crate) fn clear_external_selection_offer_for_tests(
        &mut self,
        kind: crate::xwayland::XwaylandSelectionKind,
    ) {
        self.data_bridge
            .selection_wire
            .clear_external_offer_for_tests(self.generation, kind);
    }

    pub(crate) fn next_adoption_deadline_ns(&self) -> Option<u64> {
        self.adoption.next_deadline_ns()
    }
}

#[derive(Debug)]
pub(crate) struct XwmDeadlineOutcome {
    pub(crate) adoption_timeout_summary: bool,
    pub(crate) adoption_metrics: adoption::AdoptionMetrics,
    pub(crate) error: Option<XwmError>,
}
