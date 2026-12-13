use super::*;
use std::collections::HashSet;

use oblivion_one::xwayland::X11WindowHandle;
use oblivion_one::xwayland::trace::{self, TraceFields};
use oblivion_one::xwayland::xwm::{XwmCommand, XwmEvent};

#[derive(Debug, Default)]
pub(super) struct XwaylandProxySelectionSyncState {
    stamps: [Option<XwaylandProxySyncStamp>; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct XwaylandProxySyncStamp {
    xwayland_generation: oblivion_one::xwayland::XwaylandGeneration,
    selection_generation: u64,
}

impl XwaylandProxySelectionSyncState {
    fn snapshots_to_submit(
        &self,
        xwayland_generation: oblivion_one::xwayland::XwaylandGeneration,
        snapshots: impl IntoIterator<Item = oblivion_one::xwayland::XwaylandProxySelectionSnapshot>,
    ) -> Vec<oblivion_one::xwayland::XwaylandProxySelectionSnapshot> {
        snapshots
            .into_iter()
            .filter(|snapshot| {
                let stamp = XwaylandProxySyncStamp {
                    xwayland_generation,
                    selection_generation: snapshot.selection_generation,
                };
                self.stamps[proxy_snapshot_index(snapshot.kind)] != Some(stamp)
            })
            .collect()
    }

    fn mark_submitted(
        &mut self,
        xwayland_generation: oblivion_one::xwayland::XwaylandGeneration,
        snapshots: &[oblivion_one::xwayland::XwaylandProxySelectionSnapshot],
    ) {
        for snapshot in snapshots {
            self.stamps[proxy_snapshot_index(snapshot.kind)] = Some(XwaylandProxySyncStamp {
                xwayland_generation,
                selection_generation: snapshot.selection_generation,
            });
        }
    }
}

const fn proxy_snapshot_index(kind: oblivion_one::xwayland::XwaylandSelectionKind) -> usize {
    match kind {
        oblivion_one::xwayland::XwaylandSelectionKind::Clipboard => 0,
        oblivion_one::xwayland::XwaylandSelectionKind::Primary => 1,
    }
}

fn coalesce_client_list_sync(mut commands: Vec<XwmCommand>) -> Vec<XwmCommand> {
    // Most batches contain no client-list mutation. Reuse the original allocation.
    let mut latest_snapshot = None;
    commands.retain_mut(|command| {
        if matches!(command, XwmCommand::SyncClientLists { .. }) {
            latest_snapshot = Some(std::mem::replace(
                command,
                XwmCommand::SyncClientLists {
                    client_list: Vec::new(),
                    stacking: Vec::new(),
                },
            ));
            false
        } else {
            true
        }
    });
    commands.extend(latest_snapshot);
    commands
}

fn transfer_astrea_shell_authorization(
    server: &mut OwnCompositorServer,
    kind: ProcessKind,
    pid: u32,
    restarted_pid: Option<u32>,
) -> Option<u32> {
    if kind != ProcessKind::ShellSessionCritical {
        return None;
    }
    server.revoke_astrea_shell_pid(pid);
    if let Some(restarted_pid) = restarted_pid {
        server.authorize_astrea_shell_pid(restarted_pid);
    }
    restarted_pid
}

#[derive(Debug, Default)]
struct DestroyedCommandNormalization {
    commands: Vec<XwmCommand>,
    pruned_commands: usize,
    pruned_handles: usize,
}

fn normalize_destroyed_xwayland_commands(
    commands: Vec<XwmCommand>,
    destroyed: &HashSet<X11WindowHandle>,
) -> DestroyedCommandNormalization {
    if destroyed.is_empty() {
        return DestroyedCommandNormalization {
            commands,
            ..Default::default()
        };
    }
    let mut normalized = Vec::with_capacity(commands.len());
    let mut pruned_commands = 0;
    let mut pruned_handles = 0;
    for command in commands {
        let command = match command {
            XwmCommand::Map(handle)
            | XwmCommand::Unmap(handle)
            | XwmCommand::Configure { window: handle, .. }
            | XwmCommand::ConfigureFrame { window: handle, .. }
            | XwmCommand::ConfigureNotify { window: handle, .. }
            | XwmCommand::Raise(handle)
            | XwmCommand::Close(handle)
            | XwmCommand::SetState { window: handle, .. }
            | XwmCommand::BeginResizeSync { window: handle, .. }
            | XwmCommand::SetAllowCommits { window: handle, .. }
            | XwmCommand::ReleaseResizeCommits { window: handle, .. }
            | XwmCommand::CompleteResizeSync(handle)
                if destroyed.contains(&handle) =>
            {
                pruned_commands += 1;
                pruned_handles += 1;
                continue;
            }
            XwmCommand::Focus {
                window: Some(handle),
                ..
            } if destroyed.contains(&handle) => {
                pruned_commands += 1;
                pruned_handles += 1;
                continue;
            }
            XwmCommand::Stack { window, .. } if destroyed.contains(&window) => {
                pruned_commands += 1;
                pruned_handles += 1;
                continue;
            }
            XwmCommand::Stack {
                window,
                sibling,
                mode,
            } => {
                let sibling_was_pruned = sibling.is_some_and(|handle| destroyed.contains(&handle));
                pruned_handles += usize::from(sibling_was_pruned);
                XwmCommand::Stack {
                    window,
                    sibling: sibling.filter(|handle| !destroyed.contains(handle)),
                    mode,
                }
            }
            XwmCommand::RaiseAndSync {
                window,
                client_list,
                stacking,
            } => {
                let (client_list, client_pruned) = prune_destroyed_handles(client_list, destroyed);
                let (stacking, stacking_pruned) = prune_destroyed_handles(stacking, destroyed);
                pruned_handles += client_pruned + stacking_pruned;
                if destroyed.contains(&window) {
                    pruned_commands += 1;
                    pruned_handles += 1;
                    XwmCommand::SyncClientLists {
                        client_list,
                        stacking,
                    }
                } else {
                    XwmCommand::RaiseAndSync {
                        window,
                        client_list,
                        stacking,
                    }
                }
            }
            XwmCommand::RestackExact {
                order,
                client_list,
                stacking,
            } => {
                let (order, order_pruned) = prune_destroyed_handles(order, destroyed);
                let (client_list, client_pruned) = prune_destroyed_handles(client_list, destroyed);
                let (stacking, stacking_pruned) = prune_destroyed_handles(stacking, destroyed);
                pruned_handles += order_pruned + client_pruned + stacking_pruned;
                XwmCommand::RestackExact {
                    order,
                    client_list,
                    stacking,
                }
            }
            XwmCommand::RaiseFamily { family } => {
                let (family, family_pruned) = prune_destroyed_handles(family, destroyed);
                pruned_handles += family_pruned;
                XwmCommand::RaiseFamily { family }
            }
            XwmCommand::StackFamily { family, mode } => {
                let (family, family_pruned) = prune_destroyed_handles(family, destroyed);
                pruned_handles += family_pruned;
                XwmCommand::StackFamily { family, mode }
            }
            XwmCommand::SyncClientLists {
                client_list,
                stacking,
            } => {
                let (client_list, client_pruned) = prune_destroyed_handles(client_list, destroyed);
                let (stacking, stacking_pruned) = prune_destroyed_handles(stacking, destroyed);
                pruned_handles += client_pruned + stacking_pruned;
                XwmCommand::SyncClientLists {
                    client_list,
                    stacking,
                }
            }
            command => command,
        };
        normalized.push(command);
    }
    DestroyedCommandNormalization {
        commands: normalized,
        pruned_commands,
        pruned_handles,
    }
}

fn prune_destroyed_handles(
    handles: Vec<X11WindowHandle>,
    destroyed: &HashSet<X11WindowHandle>,
) -> (Vec<X11WindowHandle>, usize) {
    let mut pruned_handles = 0;
    let handles = handles
        .into_iter()
        .filter(|handle| {
            let keep = !destroyed.contains(handle);
            pruned_handles += usize::from(!keep);
            keep
        })
        .collect();
    (handles, pruned_handles)
}

impl NativeRuntime {
    /// Synchronize one bounded pass across the compositor-owned DND outbox and
    /// the generation-owned XWM wire adapter.
    pub(super) fn sync_xwayland_dnd(&mut self) -> NativeResult<()> {
        if self.xwayland.is_satellite() {
            return Ok(());
        }
        for feedback in self.xwayland.take_managed_dnd_feedback() {
            match feedback {
                oblivion_one::xwayland::XwaylandDndFeedback::Status {
                    session_id,
                    target,
                    accepted,
                    action,
                } => {
                    self.server
                        .update_xwayland_dnd_target_status(session_id, target, accepted, action);
                }
                oblivion_one::xwayland::XwaylandDndFeedback::Terminal {
                    session_id,
                    target,
                    accepted,
                    action,
                } => {
                    self.server
                        .finish_xwayland_dnd_target(session_id, target, accepted, action);
                }
            }
        }

        if self.xwayland.state_kind() != oblivion_one::xwayland::XwaylandStateKind::Running {
            return Ok(());
        }
        let Some(generation) = self.xwayland.generation() else {
            return Ok(());
        };

        let mut incoming_wayland_events = false;
        let mut incoming_drop_results = Vec::new();
        let mut incoming_cancel_results = Vec::new();
        for event in self.xwayland.take_managed_incoming_dnd_events() {
            match event {
                oblivion_one::xwayland::XwaylandDndIncomingEvent::Drop { offer_id } => {
                    let accepted = self.server.drop_xwayland_dnd(offer_id);
                    if !accepted {
                        incoming_wayland_events |= self.server.cancel_xwayland_dnd(offer_id);
                    }
                    incoming_wayland_events |= accepted;
                    incoming_drop_results.push((offer_id, accepted));
                }
                oblivion_one::xwayland::XwaylandDndIncomingEvent::CancelAfterDrop { offer_id } => {
                    let finished = self.server.finish_xwayland_dnd(offer_id, false);
                    let cancelled = finished || self.server.cancel_xwayland_dnd(offer_id);
                    incoming_wayland_events |= cancelled;
                    incoming_cancel_results.push((offer_id, cancelled));
                }
                event => {
                    incoming_wayland_events |= self.server.apply_xwayland_dnd_incoming_event(event);
                }
            }
        }
        if incoming_wayland_events {
            // Deliver data_offer/enter/motion/source_actions before feeding the
            // resulting canonical SourceFeedback back to the XWM.
            self.server.flush_wayland_clients()?;
        }
        for (offer_id, accepted) in incoming_drop_results {
            self.xwayland.resolve_managed_incoming_dnd_drop(
                offer_id,
                accepted,
                &mut self.process_supervisor,
            )?;
        }
        for (offer_id, cancelled) in incoming_cancel_results {
            self.xwayland
                .resolve_managed_incoming_dnd_cancel_after_drop(
                    offer_id,
                    cancelled,
                    &mut self.process_supervisor,
                )?;
        }

        let transitions = self.server.take_xwayland_dnd_transitions();
        let current_transitions = transitions
            .into_iter()
            .filter(|transition| transition.generation() == generation)
            .collect::<Vec<_>>();
        self.xwayland.submit_managed_dnd_transitions(
            generation,
            current_transitions,
            &mut self.process_supervisor,
        )?;

        let requests = self.xwayland.take_managed_dnd_source_data_requests();
        let mut results = Vec::with_capacity(requests.len());
        let mut accepted_any = false;
        for request in requests {
            let transfer_id = request.transfer_id;
            let accepted = self
                .xwayland
                .managed_dnd_source_is_current(transfer_id.source)
                && self.server.request_xwayland_dnd_source_data(request);
            accepted_any |= accepted;
            results.push((transfer_id, accepted));
        }
        if accepted_any {
            self.server.flush_wayland_clients()?;
        }
        self.xwayland
            .resolve_managed_dnd_source_data_requests(results, &mut self.process_supervisor)?;
        let incoming_data_requests = self.server.take_xwayland_dnd_data_requests();
        self.xwayland.submit_managed_incoming_dnd_data_requests(
            incoming_data_requests,
            &mut self.process_supervisor,
        )?;
        self.sync_xwayland_reactor_sources()?;
        Ok(())
    }

    pub(super) fn sync_xwayland_selection_metadata(&mut self) -> NativeResult<()> {
        if self.xwayland.is_satellite() {
            return Ok(());
        }
        for event in self.xwayland.take_managed_selection_events() {
            self.server.apply_xwayland_selection_event(event);
        }
        if self.xwayland.state_kind() != oblivion_one::xwayland::XwaylandStateKind::Running {
            return Ok(());
        }
        let Some(generation) = self.xwayland.generation() else {
            return Ok(());
        };
        let snapshots = [
            self.server.xwayland_proxy_selection_snapshot(
                oblivion_one::xwayland::XwaylandSelectionKind::Clipboard,
            ),
            self.server.xwayland_proxy_selection_snapshot(
                oblivion_one::xwayland::XwaylandSelectionKind::Primary,
            ),
        ];
        let pending = self
            .xwayland_proxy_selection_sync
            .snapshots_to_submit(generation, snapshots);
        if pending.is_empty() {
            return Ok(());
        }
        let submitted = self.xwayland.submit_managed_proxy_selection_snapshots(
            generation,
            pending.iter().cloned(),
            &mut self.process_supervisor,
        )?;
        if submitted {
            self.xwayland_proxy_selection_sync
                .mark_submitted(generation, &pending);
        }
        Ok(())
    }

    pub(super) fn submit_xwayland_selection_data_requests(&mut self) -> NativeResult<()> {
        if self.xwayland.is_satellite() {
            return Ok(());
        }
        let requests = self.server.take_xwayland_selection_data_requests();
        if requests.is_empty() {
            return Ok(());
        }
        self.xwayland
            .submit_managed_selection_data_requests(requests, &mut self.process_supervisor)?;
        self.sync_xwayland_reactor_sources()
    }

    pub(super) fn service_xwayland_proxy_selection_data_requests(&mut self) -> NativeResult<()> {
        if self.xwayland.is_satellite() {
            return Ok(());
        }
        let requests = self.xwayland.take_managed_proxy_selection_data_requests();
        if requests.is_empty() {
            return Ok(());
        }
        let mut results = Vec::with_capacity(requests.len());
        let mut accepted_any = false;
        for request in requests {
            let transfer_id = request.transfer_id;
            let accepted = self.server.request_xwayland_proxy_selection_data(
                request.proxy_id,
                request.mime_type,
                request.sink,
            );
            accepted_any |= accepted;
            results.push((transfer_id, accepted));
        }
        if accepted_any {
            self.server.flush_wayland_clients()?;
        }
        self.xwayland
            .resolve_managed_proxy_selection_data_requests(results, &mut self.process_supervisor)?;
        self.sync_xwayland_reactor_sources()
    }

    pub(super) fn initialize_managed_xwayland(&mut self) -> NativeResult<()> {
        if !self.xwayland.is_managed()
            || self.xwayland.state_kind() != oblivion_one::xwayland::XwaylandStateKind::Starting
        {
            return Ok(());
        }
        let Some(generation) = self.xwayland.generation() else {
            return Ok(());
        };
        match self
            .xwayland
            .initialize_managed_xwm(generation, &mut self.process_supervisor)
        {
            Ok(()) => self.sync_xwayland_reactor_sources(),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                self.sync_xwayland_reactor_sources()
            }
            Err(error) => {
                eprintln!("native XWayland managed startup contained: {error}");
                self.sync_xwayland_reactor_sources()
            }
        }
    }

    pub(super) fn dispatch_xwayland_scene_batch(&mut self) -> NativeResult<bool> {
        // Satellite windows arrive as ordinary Wayland surfaces. Do not open
        // a managed XWM transaction for their frame callbacks or commits.
        if self.xwayland.is_satellite() {
            return Ok(false);
        }
        let token = self.server.begin_xwayland_scene_batch().map_err(|error| {
            std::io::Error::other(format!("begin XWayland scene batch: {error:?}"))
        })?;
        let result = self.dispatch_xwayland_scene_batch_inner(token);
        if result.is_err() {
            let _ = self.server.abort_xwayland_scene_batch(token);
        }
        result
    }

    fn dispatch_xwayland_scene_batch_inner(
        &mut self,
        token: oblivion_one::compositor::XwaylandSceneBatchToken,
    ) -> NativeResult<bool> {
        let association_events = self.server.take_xwayland_association_events();
        self.xwayland.record_association_events(&association_events);
        self.dispatch_xwayland_association_events();
        self.dispatch_xwayland_buffer_ready();

        let translation_started = std::time::Instant::now();
        let mut commands = Vec::new();
        let mut destroyed = HashSet::new();
        let mut events_processed = 0;
        for event in self.xwayland.take_managed_xwm_events() {
            events_processed += 1;
            if let XwmEvent::WindowDestroyed(handle) = &event {
                destroyed.insert(*handle);
            }
            trace::emit("xwm_event_dispatched", || {
                TraceFields::new()
                    .field("source", "native_runtime")
                    .field("event", format!("{event:?}"))
            });
            commands.extend(self.server.apply_xwayland_window_event(event));
        }
        let translation_us = translation_started.elapsed().as_micros() as u64;
        commands.extend(
            self.server
                .commit_xwayland_scene_batch(token)
                .map_err(|error| {
                    std::io::Error::other(format!("commit XWayland scene batch: {error:?}"))
                })?,
        );
        let repaint_requested = self.server.take_xwayland_scene_repaint_request();
        let now_ns = monotonic_now_ns()?;
        commands.extend(self.server.take_xwayland_backend_commands(now_ns));
        let has_focus_command = commands
            .iter()
            .any(|command| matches!(command, XwmCommand::Focus { .. }));
        if !has_focus_command {
            self.xwayland
                .handle_focus_deadline(now_ns, &mut self.process_supervisor)?;
        }
        let normalization = normalize_destroyed_xwayland_commands(commands, &destroyed);
        if normalization.pruned_commands > 0 || normalization.pruned_handles > 0 {
            let sample_terminal = destroyed.iter().next().copied();
            self.xwayland.note_runtime_xwayland_same_batch_pruning(
                destroyed.len(),
                sample_terminal.map(|handle| handle.xid()),
                sample_terminal.map(|handle| handle.generation().get()),
                normalization.pruned_commands,
                normalization.pruned_handles,
            );
        }
        let execution_started = std::time::Instant::now();
        let commands = coalesce_client_list_sync(normalization.commands);
        let command_count = commands.len();
        if self.slow_cycle_trace.enabled() {
            self.slow_cycle_trace
                .note_xwayland_scene(events_processed, command_count);
        }
        for command in commands {
            let _ = self
                .xwayland
                .execute_managed_command(&mut self.process_supervisor, command);
        }
        self.xwayland.note_runtime_xwayland_timing(
            events_processed,
            command_count,
            translation_us,
            execution_started.elapsed().as_micros() as u64,
        );
        let _ = self
            .xwayland
            .flush_managed_commands(&mut self.process_supervisor);
        Ok(repaint_requested)
    }

    pub(super) fn dispatch_xwayland_buffer_ready(&mut self) {
        for (generation, surface_id) in self.server.take_xwayland_buffer_level_events() {
            trace::emit("buffer_ready_event_dispatched", || {
                TraceFields::new()
                    .field("source", "native_runtime")
                    .field("generation", generation.get())
                    .field("surface_id", surface_id)
            });
            let _ = self.xwayland.mark_managed_surface_buffer_ready(
                &mut self.process_supervisor,
                generation,
                surface_id,
            );
        }
        for event in self.server.take_xwayland_buffer_ready_events() {
            trace::emit("commit_observed_dispatched", || {
                TraceFields::new()
                    .field("source", "native_runtime")
                    .field("generation", event.generation.get())
                    .field("surface_id", event.surface_id)
                    .field("association_serial", event.association_serial.get())
                    .field("commit_sequence", event.commit_sequence.get())
            });
            let _ = self
                .xwayland
                .mark_managed_surface_commit_observed(&mut self.process_supervisor, event);
        }
    }

    pub(super) fn dispatch_xwayland_association_events(&mut self) {
        for event in self.xwayland.take_managed_association_events() {
            trace::emit("xwm_association_event_dispatched", || {
                TraceFields::new()
                    .field("source", "native_runtime")
                    .field("event", format!("{event:?}"))
            });
            self.server.apply_xwayland_association_event(event);
        }
    }

    pub(super) fn reap_supervised_children(
        &mut self,
        cycle: &NativeCycleState,
    ) -> NativeResult<()> {
        oblivion_one::application_scope::poll_status();
        self.astrea_launch_tracker.prune_dead();
        if !cycle.wakeup.reasons.child_signal()
            && self.shutdown.state() != ShutdownState::StoppingChildren
        {
            return Ok(());
        }
        for exit in self.process_supervisor.reap_exited_after_signal_poll()? {
            if self.server.greeter_pid()==Some(exit.pid) {
                self.server.revoke_greeter_client();
                if self.shutdown.is_running(){
                    if !exit.status.success(){self.server.record_greeter_failure();}else{self.server.record_greeter_completed();}
                    self.request_native_shutdown_before_child_processing()?;
                }
            }
            let xwayland_exit = self.xwayland.handle_process_exit(&exit)?;
            if xwayland_exit {
                self.revoke_xwayland_private_client();
                // A clean satellite exit re-arms the listening sockets.
                // Reconcile here rather than depend on a subsequent XWM batch.
                self.sync_xwayland_reactor_sources()?;
            }
            if exit.kind == ProcessKind::ShellSessionCritical {
                let transferred_pid = transfer_astrea_shell_authorization(
                    &mut self.server,
                    exit.kind,
                    exit.pid,
                    exit.restarted_pid,
                );
                if let Some(restarted_pid) = transferred_pid {
                    eprintln!(
                        "oblivion-one shell authorization: revoked_pid={} authorized_pid={restarted_pid}",
                        exit.pid,
                    );
                } else {
                    eprintln!(
                        "oblivion-one shell authorization: revoked_pid={} replacement=none",
                        exit.pid,
                    );
                }
            }
            let finished_status = astrea_launch_finished_status(exit.status);
            self.perf.log("process.exit", || {
                vec![
                    NativePerfField::str("kind", exit.kind.as_str()),
                    NativePerfField::u64("pid", u64::from(exit.pid)),
                    NativePerfField::str("exit_code", finished_status.to_string()),
                    NativePerfField::u64("restarted_pid", exit.restarted_pid.map_or(0, u64::from)),
                ]
            });
            if self.astrea_launch_tracker.complete(exit.pid, exit.status) {
                self.perf.log("shell_control.finished", || {
                    vec![
                        NativePerfField::u64("pid", u64::from(exit.pid)),
                        NativePerfField::str("status", finished_status.to_string()),
                    ]
                });
            }
        }
        Ok(())
    }

    pub(super) fn dispatch_xwayland_shell_binds(&mut self) -> NativeResult<()> {
        for identity in self.server.take_xwayland_shell_bind_events() {
            self.xwayland
                .handle_shell_bind_for_client(identity.generation, &identity.client_id)?;
        }
        Ok(())
    }

    pub(super) fn dispatch_xwayland_client_disconnects(&mut self) -> NativeResult<()> {
        for identity in self.server.take_xwayland_client_disconnect_events() {
            if self.xwayland_client_identity.as_ref() != Some(&identity) {
                self.xwayland.record_stale_reactor_event();
                continue;
            }
            self.xwayland_client_identity = None;
            self.xwayland.handle_private_client_disconnected(
                identity.generation,
                &mut self.process_supervisor,
            )?;
        }
        Ok(())
    }

    pub(super) fn dispatch_xwayland_events(&mut self, wakeup: &NativeWakeup) -> NativeResult<()> {
        let mut started_generation = None;
        let mut drained_readable_xwm = false;
        for event in wakeup.xwayland_events.iter().copied() {
            let Some((_, registration)) = self
                .xwayland_reactor_tokens
                .iter()
                .find(|(token, _)| *token == event.token)
                .copied()
            else {
                self.xwayland.record_stale_reactor_event();
                eprintln!(
                    "oblivion-one xwayland: event=xwm_reactor_rejected reason=missing_registration"
                );
                continue;
            };
            if registration.purpose == XwaylandReactorPurpose::Xwm
                && registration.generation == self.xwayland.generation()
                && event.flags & libc::EPOLLIN as u32 != 0
            {
                drained_readable_xwm = true;
            }
            let continuation = match self.xwayland.handle_reactor_event_with_token(
                registration.purpose,
                registration.generation,
                event.flags,
                event.token.raw(),
                &mut self.process_supervisor,
            ) {
                Ok(continuation) => continuation,
                Err(error) => {
                    eprintln!(
                        "native XWayland event contained generation={:?} purpose={:?}: {error}",
                        registration.generation, registration.purpose
                    );
                    false
                }
            };
            if continuation
                && matches!(
                    registration.purpose,
                    XwaylandReactorPurpose::ListenFilesystem
                        | XwaylandReactorPurpose::ListenAbstract
                )
            {
                started_generation = self.xwayland.generation();
            }
            if continuation {
                self.request_native_continuation(NativeContinuationReason::XwaylandContinuation)?;
            }
        }
        // A continuation can be delivered by eventfd alone, after x11rb has
        // already consumed the socket bytes. Do not wait for another X11 event.
        if !drained_readable_xwm
            && wakeup
                .continuation
                .contains(NativeContinuationReason::XwaylandContinuation)
            && self
                .xwayland
                .resume_managed_xwm(&mut self.process_supervisor)
        {
            self.request_native_continuation(NativeContinuationReason::XwaylandContinuation)?;
        }
        self.sync_xwayland_reactor_sources()?;
        if let Some(generation) = started_generation {
            if let Err(error) = self
                .xwayland
                .probe_displayfd(generation, &mut self.process_supervisor)
            {
                eprintln!(
                    "native XWayland displayfd probe contained generation={generation:?}: {error}"
                );
            }
            self.sync_xwayland_reactor_sources()?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "xwayland_proxy_selection_sync_tests.rs"]
mod proxy_selection_sync_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_shell_restart_transfers_authorization_to_replacement() {
        let socket_name = format!("typhon-shell-auth-transfer-{}", std::process::id());
        let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
        let old_pid = 41;
        let replacement_pid = 42;
        server.authorize_astrea_shell_pid(old_pid);

        assert_eq!(
            transfer_astrea_shell_authorization(
                &mut server,
                ProcessKind::ShellSessionCritical,
                old_pid,
                Some(replacement_pid),
            ),
            Some(replacement_pid)
        );
    }

    #[test]
    fn suppressed_critical_restart_revokes_old_pid_and_pid_reuse_stays_unauthorized() {
        let socket_name = format!("typhon-shell-auth-suppressed-{}", std::process::id());
        let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
        let old_pid = 51;
        server.authorize_astrea_shell_pid(old_pid);

        assert_eq!(
            transfer_astrea_shell_authorization(
                &mut server,
                ProcessKind::ShellSessionCritical,
                old_pid,
                None,
            ),
            None
        );
    }

    #[test]
    fn noncritical_process_exit_does_not_change_shell_authorization() {
        let socket_name = format!("typhon-shell-auth-noncritical-{}", std::process::id());
        let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
        let old_pid = 61;
        let replacement_pid = 62;
        server.authorize_astrea_shell_pid(old_pid);

        assert_eq!(
            transfer_astrea_shell_authorization(
                &mut server,
                ProcessKind::Application,
                old_pid,
                Some(replacement_pid),
            ),
            None
        );
    }

    #[test]
    fn coalesce_client_list_sync_keeps_only_final_snapshot_after_other_commands() {
        let final_snapshot = XwmCommand::SyncClientLists {
            client_list: Vec::new(),
            stacking: Vec::new(),
        };

        let commands = coalesce_client_list_sync(vec![
            XwmCommand::SyncClientLists {
                client_list: Vec::new(),
                stacking: Vec::new(),
            },
            XwmCommand::Focus {
                window: None,
                timestamp: 42,
            },
            final_snapshot.clone(),
        ]);

        assert_eq!(
            commands,
            vec![
                XwmCommand::Focus {
                    window: None,
                    timestamp: 42,
                },
                final_snapshot,
            ]
        );
    }

    #[test]
    fn coalesce_client_list_sync_leaves_non_snapshot_batch_unchanged() {
        let commands = vec![XwmCommand::Focus {
            window: None,
            timestamp: 7,
        }];

        assert_eq!(coalesce_client_list_sync(commands.clone()), commands,);
    }

    #[test]
    fn same_batch_destroy_prunes_obsolete_commands_without_reordering_live_work() {
        let generation = oblivion_one::xwayland::XwaylandGeneration::new(
            std::num::NonZeroU64::new(1).expect("nonzero generation"),
        );
        let dead = X11WindowHandle::new(generation, 10);
        let live = X11WindowHandle::new(generation, 11);
        let destroyed = HashSet::from([dead]);

        let normalization = normalize_destroyed_xwayland_commands(
            vec![
                XwmCommand::Configure {
                    window: dead,
                    geometry: Default::default(),
                    fields: Default::default(),
                    source: oblivion_one::xwayland::xwm::ConfigureSource::Compositor,
                    border_width: 0,
                    resize_epoch: None,
                },
                XwmCommand::SetState {
                    window: dead,
                    state: Default::default(),
                },
                XwmCommand::Stack {
                    window: live,
                    sibling: Some(dead),
                    mode: oblivion_one::xwayland::xwm::X11StackMode::Above,
                },
                XwmCommand::SyncClientLists {
                    client_list: vec![dead, live],
                    stacking: vec![live, dead],
                },
            ],
            &destroyed,
        );

        assert_eq!(
            normalization.commands,
            vec![
                XwmCommand::Stack {
                    window: live,
                    sibling: None,
                    mode: oblivion_one::xwayland::xwm::X11StackMode::Above,
                },
                XwmCommand::SyncClientLists {
                    client_list: vec![live],
                    stacking: vec![live],
                },
            ]
        );
        assert_eq!(normalization.pruned_commands, 2);
        assert_eq!(normalization.pruned_handles, 5);
    }
}
