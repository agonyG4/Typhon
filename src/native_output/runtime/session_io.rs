use super::presentation_transactions::{
    complete_dropped_output_transaction, discard_presentation_feedback_obligation,
};
use super::*;
use oblivion_one::compositor::FrameBatchDiscardReason;
use oblivion_one::native::kms::KmsBackendKind;

fn validate_pending_session_recovery_output(
    current_output_id: OutputId,
    pending_output_id: OutputId,
) -> NativeResult<()> {
    if current_output_id != pending_output_id {
        return Err(io::Error::other("session recovery output identity mismatch").into());
    }
    Ok(())
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeIoOperation {
    SeatDispatch,
    SeatDisableAcknowledged,
    InputSuspend,
    InputResume,
    RawInputDiscard,
    RawInputAction,
    ExplicitSyncPark,
    RenderWorkerQuiesce,
    KmsWorkerQuiesce,
    KmsWorkerJoin,
    RenderWorkerRebindAcknowledged,
    KmsWorkerForceShutdownAbandon,
    ExplicitSyncRearm,
    ExplicitSyncNotifier,
    KmsWorkerStopAdmission,
    PageflipQuarantine,
    PageflipRetire,
    PresentedPlaneRebase,
    PageflipDrain,
    PageflipSubmit,
    ScanoutPresent,
    DrmSourceUnregister,
    DrmSourceRegister,
    KmsRecovery,
    SessionRecoveryAbort,
    KmsRestore,
    KmsTargetDestroy,
    AtomicCommit,
    LegacyCommit,
    HardwareCursorDrm,
    HardwareCursorSessionRetire,
    SchedulerRearm,
    WaylandProgress,
    DestructorDisarm,
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct NativeIoRecorder {
    operations: Vec<NativeIoOperation>,
}

#[cfg(test)]
impl NativeIoRecorder {
    pub(crate) fn record(&mut self, operation: NativeIoOperation) {
        self.operations.push(operation);
    }

    #[cfg(test)]
    pub(crate) fn operations(&self) -> &[NativeIoOperation] {
        &self.operations
    }
}

pub(crate) trait NativeSessionIo {
    fn observe(&mut self, _operation: NativeIoOperation) {}

    fn suspend_input(&mut self) -> NativeResult<()>;
    fn park_explicit_sync(&mut self) -> NativeResult<()>;
    fn quiesce_render_worker(&mut self) -> NativeResult<()> {
        Ok(())
    }
    fn quiesce_kms_worker(&mut self) -> NativeResult<()> {
        Ok(())
    }
    fn join_kms_worker(&mut self) -> NativeResult<()> {
        Ok(())
    }
    fn quarantine_pageflip(&mut self) -> NativeResult<()>;
    fn unregister_drm_source(&mut self) -> NativeResult<()>;
    fn retire_hardware_cursor_for_session(&mut self) -> NativeResult<()>;
    fn recover_kms_pipeline(&mut self) -> NativeResult<()>;
    fn abort_recovery_for_session_suspend(&mut self) -> NativeResult<()> {
        Ok(())
    }
    fn retire_quarantined_pageflip(&mut self) -> NativeResult<NativeSessionRecoveryProgress>;
    fn register_suspended_recovery_fence(
        &mut self,
    ) -> NativeResult<NativeSessionRecoveryFenceRegistration> {
        Ok(NativeSessionRecoveryFenceRegistration::Registered)
    }
    fn rearm_explicit_sync(&mut self) -> NativeResult<()>;
    fn recover_hardware_cursor(&mut self) -> NativeResult<()>;
    fn register_drm_source(&mut self) -> NativeResult<()>;
    fn rebind_render_generation(&mut self) -> NativeResult<()> {
        Ok(())
    }
    fn rearm_scheduler(&mut self) -> NativeResult<()>;
    fn resume_input(&mut self) -> NativeResult<()>;

    fn progress_wayland(&mut self) -> NativeResult<()>;
    fn discard_input(&mut self) -> NativeResult<()>;
    fn disarm_drm_destructors(&mut self);
}

pub(crate) fn quiesce_and_acknowledge<I: NativeSessionIo>(
    io: &mut I,
    acknowledge: impl FnOnce(&mut I) -> NativeResult<()>,
) -> NativeResult<()> {
    io.observe(NativeIoOperation::InputSuspend);
    io.suspend_input()?;
    io.observe(NativeIoOperation::ExplicitSyncPark);
    io.park_explicit_sync()?;
    io.observe(NativeIoOperation::RenderWorkerQuiesce);
    io.quiesce_render_worker()?;
    io.observe(NativeIoOperation::KmsWorkerQuiesce);
    io.quiesce_kms_worker()?;
    io.observe(NativeIoOperation::KmsWorkerJoin);
    io.join_kms_worker()?;
    io.observe(NativeIoOperation::PageflipQuarantine);
    io.quarantine_pageflip()?;
    io.observe(NativeIoOperation::DrmSourceUnregister);
    io.unregister_drm_source()?;
    io.observe(NativeIoOperation::HardwareCursorSessionRetire);
    io.retire_hardware_cursor_for_session()?;
    acknowledge(io)
}

fn finish_native_output_recovery(
    io: &mut impl NativeSessionIo,
) -> NativeResult<NativeSessionRecoveryProgress> {
    io.observe(NativeIoOperation::PageflipRetire);
    match io.retire_quarantined_pageflip()? {
        NativeSessionRecoveryProgress::WaitingForSuspendedFence => {
            match io.register_suspended_recovery_fence()? {
                NativeSessionRecoveryFenceRegistration::Registered => {
                    return Ok(NativeSessionRecoveryProgress::WaitingForSuspendedFence);
                }
                NativeSessionRecoveryFenceRegistration::AlreadySignaled => {
                    io.observe(NativeIoOperation::PageflipRetire);
                    if io.retire_quarantined_pageflip()? != NativeSessionRecoveryProgress::Complete
                    {
                        return Err(io::Error::other(
                            "suspended recovery fence disappeared without becoming complete",
                        )
                        .into());
                    }
                }
            }
        }
        NativeSessionRecoveryProgress::Complete => {}
    }
    io.observe(NativeIoOperation::PresentedPlaneRebase);
    io.rebind_render_generation()?;
    io.observe(NativeIoOperation::ExplicitSyncRearm);
    io.observe(NativeIoOperation::ExplicitSyncNotifier);
    io.rearm_explicit_sync()?;
    io.observe(NativeIoOperation::HardwareCursorDrm);
    io.recover_hardware_cursor()?;
    io.observe(NativeIoOperation::DrmSourceRegister);
    io.register_drm_source()?;
    io.observe(NativeIoOperation::SchedulerRearm);
    io.rearm_scheduler()?;
    io.observe(NativeIoOperation::InputResume);
    io.resume_input()?;
    Ok(NativeSessionRecoveryProgress::Complete)
}

pub(crate) fn recover_native_output(
    io: &mut impl NativeSessionIo,
) -> NativeResult<NativeSessionRecoveryProgress> {
    io.observe(NativeIoOperation::KmsRecovery);
    io.recover_kms_pipeline()?;
    finish_native_output_recovery(io)
}

pub(crate) fn abort_native_output_recovery_for_suspend(
    io: &mut impl NativeSessionIo,
) -> NativeResult<()> {
    io.observe(NativeIoOperation::SessionRecoveryAbort);
    io.abort_recovery_for_session_suspend()
}

pub(crate) fn continue_native_output_recovery(
    io: &mut impl NativeSessionIo,
) -> NativeResult<NativeSessionRecoveryProgress> {
    finish_native_output_recovery(io)
}

pub(crate) fn service_suspended_sources(
    io: &mut impl NativeSessionIo,
    readiness: NativeSuspendedReadiness,
) -> NativeResult<()> {
    if readiness.wayland {
        io.observe(NativeIoOperation::WaylandProgress);
        io.progress_wayland()?;
    }
    if readiness.input {
        io.observe(NativeIoOperation::RawInputDiscard);
        io.discard_input()?;
    }
    // DRM and explicit-sync sources are unregistered, timers are disarmed, and
    // redraw/cursor work remains queued in compositor state until recovery.
    let _parked = readiness.drm
        || readiness.timer
        || readiness.explicit_sync
        || readiness.redraw
        || readiness.cursor;
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeSuspendedReadiness {
    pub(crate) wayland: bool,
    pub(crate) input: bool,
    pub(crate) drm: bool,
    pub(crate) timer: bool,
    pub(crate) explicit_sync: bool,
    pub(crate) redraw: bool,
    pub(crate) cursor: bool,
}

pub(crate) fn teardown_without_drm_io(io: &mut impl NativeSessionIo) {
    io.observe(NativeIoOperation::DestructorDisarm);
    io.disarm_drm_destructors();
}

impl NativeRuntime {
    pub(super) fn quiesce_render_worker_for_teardown(&mut self) -> NativeResult<()> {
        <Self as NativeSessionIo>::quiesce_render_worker(self)
    }
}

impl NativeSessionIo for NativeRuntime {
    #[cfg(test)]
    fn observe(&mut self, operation: NativeIoOperation) {
        self.native_io_recorder.record(operation);
    }

    fn suspend_input(&mut self) -> NativeResult<()> {
        self.suspend_controller_observation()?;
        self.server.cancel_window_interaction_for_session_suspend();
        self.server
            .clear_keyboard_transient_state_for_session_switch();
        self.input_devices.suspend_for_session();
        self.input_state.clear_pressed_state_for_session_switch();
        Ok(())
    }

    fn park_explicit_sync(&mut self) -> NativeResult<()> {
        self.parked_acquire_watches.extend(
            self.acquire_watches
                .park_for_session_suspend(&mut self.event_loop)?,
        );
        Ok(())
    }

    fn quiesce_render_worker(&mut self) -> NativeResult<()> {
        self.head.render_worker_admission_stopped = true;
        if !self.head.scanout.render_worker_active() {
            return Ok(());
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            while self.head.scanout.render_worker_busy() {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "render worker did not quiesce within the session suspend bound",
                    )
                    .into());
                }
                let Some(fd) = self.head.scanout.render_worker_event_fd() else {
                    return Err(io::Error::other(
                        "active render worker has no registered completion eventfd",
                    )
                    .into());
                };
                let timeout_ms = deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, 100) as i32;
                let mut descriptor = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // The reactor was demoted before session quiescence. This
                // bounded wait returns only worker events so their ordinary
                // settlement can return slot and protocol ownership before
                // output quarantine.
                let ready = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
                if ready < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error.into());
                }
                if ready == 0 {
                    continue;
                }
                self.process_render_worker_events(false)?;
                let mut cycle =
                    NativeCycleState::for_worker_quiescence(self.head.scanout.page_flip_pending());
                self.settle_pending_render_worker_completion(&mut cycle)?;
            }

            if self.head.pending_render_worker_completion.is_some() {
                let mut cycle =
                    NativeCycleState::for_worker_quiescence(self.head.scanout.page_flip_pending());
                self.settle_pending_render_worker_completion(&mut cycle)?;
            }
            if self.drain_cursor_gpu_for_quiescence()? { continue; }
            if !self.quiesce_worker_output_candidate_step()? {
                break;
            }
        }
        if self.head.pending_render_worker_identity.is_some()
            || self.head.pending_render_worker_context.is_some()
            || self.head.pending_render_worker_outer.is_some()
            || self.head.pending_render_worker_completion.is_some()
            || self.head.pending_render_worker_capture.is_some()
            || self.pending_worker_effect_reload.is_some()
            || self.head.pending_dmabuf_release_fence.is_some()
        {
            return Err(io::Error::other(
                "render worker quiesced with reactor continuation ownership still pending",
            )
            .into());
        }
        Ok(())
    }

    fn quiesce_kms_worker(&mut self) -> NativeResult<()> {
        let _ = self.check_kms_commit_worker_health();
        if let Some(worker) = self.head.kms_commit_worker.as_ref() {
            worker.request_quiesce();
        }
        Ok(())
    }

    fn join_kms_worker(&mut self) -> NativeResult<()> {
        let Some(worker) = self.head.kms_commit_worker.take() else {
            if let Some(lifecycle)=self.head.modern_color.as_mut(){lifecycle.suspend_authority()?;}
            return Ok(());
        };
        if let Some(seat) = self.seat_session.as_ref() {
            seat.install_pre_disable_quiesce_authority(None);
        }
        let unregister_result=self.head.kms_commit_worker_reactor_token.take()
            .map(|token| self.event_loop.unregister(token)).transpose();
        let joined=worker.join();
        self.head.worker_quarantine.color_pins.extend(worker.take_joined_color_pins());
        joined.map_err(|error| {
            io::Error::other(format!("KMS commit worker join failed: {error:?}"))
        })?;
        unregister_result?;
        let mut event_error = worker.drain_eventfd().err().map(|error| error.to_string());
        let retained = std::mem::take(&mut self.head.kms_worker_event_batch);
        for event in retained.into_iter().chain(worker.drain_events()) {
            if let Err(error) = self.process_kms_worker_event_after_join_safely(event) {
                event_error = Some(error.to_string());
            }
        }
        self.defer_fatal_worker_jobs_for_teardown(worker.take_fatal_jobs())?;
        self.head
            .worker_quarantine
            .cursor_sidecars
            .extend(worker.take_pending_cursor_sidecar());
        if let Some(lifecycle)=self.head.modern_color.as_mut(){lifecycle.suspend_authority()?;}
        if let Some(error) = event_error {
            return Err(io::Error::other(error).into());
        }
        Ok(())
    }

    fn quarantine_pageflip(&mut self) -> NativeResult<()> {
        self.abandon_direct_fallback();
        self.head.frame_scheduler.abandon_for_session_suspend();
        self.head.atomic_commit_arbiter.abandon_for_recovery();
        self.head.deferred_worker_pageflip = None;
        self.head.deferred_worker_completion = None;
        self.head.cursor_output_arbitration.clear_pending();
        if let Some(cursor) = self.head.atomic_cursor.as_mut() {
            cursor.abandon_pageflip_for_recovery();
        }
        if let Some(token) = self.head.output_render_fence_token.take() {
            self.event_loop.unregister(token)?;
        }
        self.head.scene_history.discard_unpresented();
        self.head.scanout.suspend_page_flip()?;
        Ok(())
    }

    fn unregister_drm_source(&mut self) -> NativeResult<()> {
        if let Some(token) = self.drm_reactor_token.take() {
            self.event_loop.unregister(token)?;
        }
        Ok(())
    }

    fn retire_hardware_cursor_for_session(&mut self) -> NativeResult<()> {
        if let Some(cursor) = self.head.atomic_cursor.as_mut() {
            cursor.suspend_for_session();
        }
        if let Some(mut cursor) = self.head.legacy_cursor.take() {
            cursor.disarm_drm_cleanup();
        }
        Ok(())
    }

    fn recover_kms_pipeline(&mut self) -> NativeResult<()> {
        // The legacy recovery backend does not establish a color bypass
        // boundary on a modern FD. Retain pins and fail closed.
        if self.head.modern_color.is_none() && !self.head.worker_quarantine.color_pins.is_empty(){
            return Err(io::Error::other("modern color recovery requires explicit identity modeset").into());
        }
        self.abandon_direct_fallback();
        if self.head.modern_color.is_none() && self.head.kms_backend.effective_kind() == KmsBackendKind::Atomic {
            self.head
                .kms_backend
                .rediscover_atomic_pipeline_for_recovery(self.kms.file().as_fd())?;
        }
        let drm_session_generation = allocate_native_drm_session_generation();
        let output_epoch = self.head.output_epoch.next();
        let output_generation = output_epoch.get();
        let recovery = self.head.scanout.prepare_session_recovery()?;
        let framebuffer = recovery.framebuffer_id();
        let _prepared_cursor_state = if self.head.atomic_cursor.is_some() {
            let atomic = self.head.kms_backend.atomic().ok_or_else(|| {
                io::Error::other("Atomic cursor exists without an Atomic KMS backend")
            })?;
            match atomic.discovery().cursor_plane.clone() {
                Some(plane) => {
                    if let Some(cursor) = self.head.atomic_cursor.as_mut() {
                        Some(cursor.prepare_for_recovery(
                            self.kms.file(),
                            plane,
                            atomic.discovery().cursor_width,
                            atomic.discovery().cursor_height,
                            output_generation,
                        )?)
                    } else {
                        None
                    }
                }
                None => {
                    if self.cursor_preference == NativeCursorPreference::Hardware {
                        return Err(io::Error::other(
                            "Atomic cursor plane disappeared during recovery",
                        )
                        .into());
                    }
                    if let Some(mut cursor) = self.head.atomic_cursor.take() {
                        cursor.disarm_drm_cleanup();
                    }
                    self.head.cursor_render_mode = NativeCursorRenderMode::Software;
                    None
                }
            }
        } else {
            None
        };
        let effective_cursor_visible =
            resolve_native_cursor_for_server(&self.server, &self.input_state).visible;
        let cursor_kms_state = self.head.atomic_cursor.as_ref().and_then(|cursor| {
            effective_atomic_cursor_state(
                cursor,
                self.head.cursor_render_mode,
                effective_cursor_visible,
            )
            .kms_state()
            .cloned()
        });
        if let Some(lifecycle)=self.head.modern_color.as_mut(){
            use oblivion_one::native::kms::color_lifecycle::ModernModesetFrame;
            let scope=lifecycle.recovery_scope(framebuffer,output_generation)?;
            let boundary=lifecycle.modeset_identity(ModernModesetFrame{
                scope,mode:&self.head.target.mode,framebuffer,cursor:cursor_kms_state.as_ref(),input_fence:None,
            })?;
            self.head.worker_quarantine.retire_color_after_identity(&boundary);
            if !self.head.worker_quarantine.color_pins.is_empty(){
                return Err(io::Error::other("modern recovery left foreign or unproven color programs").into());
            }
        }else{
            self.recover_legacy_with_scheduled_color(framebuffer,cursor_kms_state.as_ref())?;
        }
        if let Some(cursor) = self.head.atomic_cursor.as_mut() {
            cursor.mark_synchronous_modeset_submitted(cursor_kms_state.as_ref());
        }
        let cursor = self
            .head
            .atomic_cursor
            .as_ref()
            .map(NativeAtomicCursor::presented_plane_state)
            .unwrap_or_else(
                crate::native_output::presentation::plane::PresentedCursorState::hidden,
            );
        self.pending_session_recovery = Some(PendingSessionRecovery {
            output_id: self.head.output_id,
            scanout: recovery,
            drm_session_generation,
            output_epoch,
            cursor,
        });
        self.perf.log("native.session_recovery", || {
            vec![
                NativePerfField::str("completion", "synchronous_modeset"),
                NativePerfField::str(
                    "kms_backend",
                    self.head.kms_backend.effective_kind().as_str(),
                ),
                NativePerfField::u64("framebuffer", u64::from(framebuffer.get())),
                NativePerfField::u64("output_id", self.head.output_id.get()),
                NativePerfField::u64("prepared_session_generation", drm_session_generation.get()),
                NativePerfField::u64("prepared_output_epoch", output_epoch.get()),
            ]
        });
        Ok(())
    }

    fn abort_recovery_for_session_suspend(&mut self) -> NativeResult<()> {
        if let Some(token) = self.head.output_render_fence_token.take()
            && let Err(error) = self.event_loop.unregister(token)
        {
            self.head.output_render_fence_token = Some(token);
            return Err(error.into());
        }
        self.pending_session_recovery = None;
        if let Some(cursor) = self.head.atomic_cursor.as_mut() {
            cursor.suspend_for_session();
        }
        Ok(())
    }

    fn retire_quarantined_pageflip(&mut self) -> NativeResult<NativeSessionRecoveryProgress> {
        let recovery = self.pending_session_recovery.as_ref().ok_or_else(|| {
            io::Error::other("session recovery completion has no prepared framebuffer")
        })?;
        let recovery_progress = self
            .head
            .scanout
            .complete_session_recovery(recovery.scanout)?;
        if recovery_progress != NativeSessionRecoveryProgress::Complete {
            return Ok(recovery_progress);
        }
        self.head.confirmed_kms_presentation = ConfirmedKmsPresentationState::default();
        self.head.submitted_worker_ownership.clear();
        self.head.worker_quarantine.jobs.clear();
        self.head.worker_quarantine.cursor_sidecars.clear();
        self.head.emergency_quarantined_worker_jobs.clear();
        self.head.emergency_quarantined_submitted_ownership.clear();
        let abandoned_at = MonotonicTimestampNs::new(monotonic_now_ns()?);
        let transaction_ids = self.head.output_transactions.active_transaction_ids();
        for transaction_id in transaction_ids.iter().copied() {
            let Some(transaction) = self.head.output_transactions.transaction(transaction_id)
            else {
                continue;
            };
            if !matches!(
                transaction.descriptor().content(),
                OutputTransactionContent::Direct { .. }
            ) {
                continue;
            }
            let callback_owner_leaks = direct_terminal_callback_owner_leaks(
                &mut self.server,
                transaction_id,
                transaction.descriptor().obligations(),
                DirectTerminalCallbackDisposition::Abandoned,
            );
            self.head
                .scanout
                .note_direct_callback_owner_leaks(callback_owner_leaks);
        }
        let output_transactions = &mut self.head.output_transactions;
        let server = &mut self.server;
        for transaction_id in transaction_ids {
            complete_dropped_output_transaction(
                output_transactions,
                transaction_id,
                OutputTransactionDropReason::SessionSuspended,
                abandoned_at,
                |obligations| {
                    discard_presentation_feedback_obligation(server, obligations);
                    if let Some(batch_id) = obligations.frame_batch_id() {
                        server.complete_frame_batch_after_safe_abandonment(
                            batch_id,
                            FrameBatchDiscardReason::SuspendAbandonment,
                        );
                    }
                    Ok(())
                },
            )?;
        }
        self.retire_settled_output_terminals();
        let recovery = self
            .pending_session_recovery
            .expect("session recovery remains pending until generation rebind");
        validate_pending_session_recovery_output(self.head.output_id, recovery.output_id)?;
        let snapshot_revision_before = self.head.presented_planes.revision;
        let (had_presented_primary, primary_kind) =
            self.head
                .presented_planes
                .primary
                .map_or((false, "none"), |primary| {
                    (
                        true,
                        if primary.is_direct() {
                            "direct"
                        } else {
                            "composed"
                        },
                    )
                });
        self.head
            .presented_planes
            .rebase_after_synchronous_modeset(recovery.cursor);
        self.perf.log("native.output_epoch_barrier", || {
            vec![
                NativePerfField::u64("old_output_epoch", self.head.output_epoch.get()),
                NativePerfField::u64("new_output_epoch", recovery.output_epoch.get()),
                NativePerfField::u64(
                    "old_session_generation",
                    self.drm_session_generation.get(),
                ),
                NativePerfField::u64(
                    "new_session_generation",
                    recovery.drm_session_generation.get(),
                ),
                NativePerfField::bool("had_presented_primary", had_presented_primary),
                NativePerfField::str("old_primary_kind", primary_kind),
                NativePerfField::bool("primary_pageflip_provenance_retired", true),
                NativePerfField::str(
                    "cursor_baseline",
                    match recovery.cursor.delivery {
                        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware =>
                            "hardware",
                        crate::native_output::presentation::plane::PresentedCursorDelivery::Software =>
                            "software",
                        crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden =>
                            "hidden",
                    },
                ),
                NativePerfField::u64(
                    "snapshot_revision_before",
                    snapshot_revision_before.get(),
                ),
                NativePerfField::u64("snapshot_revision_after", self.head.presented_planes.revision.get()),
            ]
        });
        Ok(NativeSessionRecoveryProgress::Complete)
    }

    fn register_suspended_recovery_fence(
        &mut self,
    ) -> NativeResult<NativeSessionRecoveryFenceRegistration> {
        if self.head.output_render_fence_token.is_some() {
            return Ok(NativeSessionRecoveryFenceRegistration::Registered);
        }
        let Some(fd) = self
            .head
            .scanout
            .explicit_output_swapchain()
            .map(|swapchain| swapchain.suspended_fence_fd())
            .transpose()?
            .flatten()
        else {
            return Ok(NativeSessionRecoveryFenceRegistration::AlreadySignaled);
        };
        self.head.output_render_fence_token = Some(
            self.event_loop
                .register(fd, NativeEventSource::OutputRenderFence)?,
        );
        Ok(NativeSessionRecoveryFenceRegistration::Registered)
    }

    fn rebind_render_generation(&mut self) -> NativeResult<()> {
        let recovery = self
            .pending_session_recovery
            .ok_or_else(|| io::Error::other("session recovery has no prepared generation"))?;
        let output_epoch = recovery.output_epoch;
        self.head.presentation_timing.reconfigure(
            KmsModeTiming::from_mode(
                &self.head.target.mode,
                self.head.output_refresh_rate.interval_ns(),
            ),
            output_epoch.get(),
        );
        self.head.cursor_timing.reconfigure(
            KmsModeTiming::from_mode(
                &self.head.target.mode,
                self.head.output_refresh_rate.interval_ns(),
            ),
            output_epoch.get(),
        );
        self.abandon_direct_fallback();
        self.head.scanout.rebind_output_epoch(
            output_epoch,
            recovery.drm_session_generation,
            self.head.kms_backend.atomic_connector_vrr_capable(),
            self.head.kms_backend.atomic_crtc_vrr_property_available(),
        )?;
        self.settle_and_rebase_session_output_frame_lanes(monotonic_now_ns()?)?;
        self.head.output_epoch = output_epoch;
        self.head.reset_vrr_output_lifetime();
        self.drm_session_generation = recovery.drm_session_generation;
        self.observe(NativeIoOperation::RenderWorkerRebindAcknowledged);
        Ok(())
    }

    fn rearm_explicit_sync(&mut self) -> NativeResult<()> {
        let output_epoch = self
            .pending_session_recovery
            .ok_or_else(|| io::Error::other("session recovery has no prepared generation"))?
            .output_epoch;
        if !apply_native_scanout_feedback(
            &mut self.server,
            &self.head.scanout,
            self.dmabuf_feedback_compatibility.target_device_override(),
        ) {
            self.head.scanout.note_dmabuf_feedback_unchanged_rebuild();
        }
        self.acquire_watches.set_output_epoch(output_epoch);
        self.restart_kms_commit_worker_after_recovery()?;
        self.rearm_parked_acquire_watches()?;
        let configuration_generation = self.head.output_configuration_generation.advance();
        self.head
            .output_capabilities
            .mode_inventory
            .requalify(configuration_generation);
        self.pending_session_recovery = None;
        // Monitors may have changed while another session owned the device.
        self.rescan_connector_inventory("session_resume");
        Ok(())
    }

    fn recover_hardware_cursor(&mut self) -> NativeResult<()> {
        if self.cursor_preference == NativeCursorPreference::Software {
            return Ok(());
        }
        if let Some(cursor) = self.head.atomic_cursor.as_mut() {
            cursor.rearm_generation(self.head.output_epoch.get());
            self.head.cursor_render_mode = NativeCursorRenderMode::Hardware;
            return Ok(());
        }
        if self.head.kms_backend.effective_kind() == KmsBackendKind::Atomic {
            if self.cursor_preference == NativeCursorPreference::Hardware {
                return Err(io::Error::other(
                    "Atomic hardware cursor was not available during session recovery",
                )
                .into());
            }
            self.head.cursor_render_mode = NativeCursorRenderMode::Software;
            return Ok(());
        }
        match NativeLegacyHardwareCursor::create(
            self.kms.file(),
            self.head.target.crtc_id,
            &self.cursor_image,
        ) {
            Ok(mut cursor) => {
                let (x, y) = self.input_state.cursor_position();
                let resolved_cursor =
                    resolve_native_cursor_for_server(&self.server, &self.input_state);
                if resolved_cursor.visible && resolved_cursor.source.legacy_hardware_eligible() {
                    cursor.enable().and_then(|()| cursor.move_to(x, y))?;
                }
                self.head.legacy_cursor = Some(cursor);
                self.head.cursor_render_mode = NativeCursorRenderMode::Hardware;
            }
            Err(error) if self.cursor_preference == NativeCursorPreference::Hardware => {
                return Err(error.into());
            }
            Err(error) => {
                eprintln!("native cursor: session recovery fell back to software: {error}");
                self.head.cursor_render_mode = NativeCursorRenderMode::Software;
            }
        }
        Ok(())
    }

    fn register_drm_source(&mut self) -> NativeResult<()> {
        self.drm_reactor_token = Some(
            self.event_loop
                .register(self.kms.file().as_raw_fd(), NativeEventSource::Drm)?,
        );
        if let Some(worker) = self.head.kms_commit_worker.as_ref() {
            self.head.kms_commit_worker_reactor_token = Some(
                self.event_loop
                    .register(worker.event_fd(), NativeEventSource::KmsCommitWorker)?,
            );
        }
        Ok(())
    }

    fn rearm_scheduler(&mut self) -> NativeResult<()> {
        let refresh_interval = Duration::from_nanos(self.head.output_refresh_rate.interval_ns());
        self.head.presentation_deadline.invalidate(refresh_interval);
        self.head.scheduled_presentation_target = None;
        self.head.render_latch_target = None;
        self.server.invalidate_commit_timing_targets();
        self.head.render_journal.reset();
        self.head.adaptive_buffering.reset();
        self.head.pending_proven_deadline_miss = None;
        self.queued_redraw_requested = true;
        // Keep the recovery fence / suspended plan until finish_resume()
        // publishes Active. Arming a live plan here races recovery.
        Ok(())
    }

    fn resume_input(&mut self) -> NativeResult<()> {
        self.input_devices.resume_after_session()?;
        self.resume_controller_observation()?;
        self.server.restore_keyboard_focus_after_session_switch();
        self.server.reconcile_window_interaction_trigger(false);
        Ok(())
    }

    fn progress_wayland(&mut self) -> NativeResult<()> {
        let _ = self.server.tick()?;
        Ok(())
    }

    fn discard_input(&mut self) -> NativeResult<()> {
        self.input_devices.discard_suspended_events();
        self.server.reconcile_window_interaction_trigger(false);
        Ok(())
    }

    fn disarm_drm_destructors(&mut self) {
        self.head.scanout.disarm_drm_cleanup();
        self.head.kms_backend.disarm_drm_io();
        if let Some(cursor) = self.head.atomic_cursor.as_mut() {
            cursor.disarm_drm_cleanup();
        }
        if let Some(cursor) = self.head.legacy_cursor.as_mut() {
            cursor.disarm_drm_cleanup();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, io, rc::Rc};

    use crate::native_output::runtime::session::NativeSessionState;

    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Operation {
        SeatDispatch,
        InputSuspend,
        ExplicitSyncPark,
        RenderWorkerQuiesce,
        KmsWorkerQuiesce,
        KmsWorkerJoin,
        PageflipQuarantine,
        DrmUnregister,
        CursorDisable,
        CursorSessionRetire,
        DisableAck,
        KmsRecovery,
        RecoveryAbort,
        PageflipRetire,
        SuspendedFenceWatch,
        ExplicitSyncRearm,
        CursorRecover,
        DrmRegister,
        SchedulerRearm,
        InputResume,
        WaylandProgress,
        InputDiscard,
        DestructorDisarm,
        KmsRestore,
        AtomicCommit,
        LegacyCommit,
        PageflipDrain,
        PageflipSubmit,
        ScanoutPresent,
        ExplicitSyncNotifier,
        FramebufferRemove,
        RawInputAction,
        SeatDisableCallback,
        PreRevokeKmsQuiesce,
        SeatDisableCallbackReturned,
    }

    #[derive(Default)]
    struct Recorder {
        operations: Vec<Operation>,
        native_io: NativeIoRecorder,
        recovery_fails: bool,
        suspended_fences_remaining: usize,
        suspended_fence_watch_count: usize,
        suspended_fence_query_fails: bool,
        suspended_fence_signaled_during_registration: bool,
        recovery_completed: bool,
    }

    struct DestructionRecorder {
        armed: bool,
        forbidden: Rc<RefCell<[usize; 11]>>,
    }

    impl Drop for DestructionRecorder {
        fn drop(&mut self) {
            if self.armed {
                let mut counters = self.forbidden.borrow_mut();
                for counter in counters.iter_mut() {
                    *counter += 1;
                }
            }
        }
    }

    impl NativeSessionIo for DestructionRecorder {
        fn suspend_input(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn park_explicit_sync(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn quarantine_pageflip(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn unregister_drm_source(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn retire_hardware_cursor_for_session(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn recover_kms_pipeline(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn retire_quarantined_pageflip(&mut self) -> NativeResult<NativeSessionRecoveryProgress> {
            Ok(NativeSessionRecoveryProgress::Complete)
        }
        fn rearm_explicit_sync(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn recover_hardware_cursor(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn register_drm_source(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn rearm_scheduler(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn resume_input(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn progress_wayland(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn discard_input(&mut self) -> NativeResult<()> {
            Ok(())
        }
        fn disarm_drm_destructors(&mut self) {
            self.armed = false;
        }
    }

    impl Recorder {
        fn push(&mut self, operation: Operation) {
            self.operations.push(operation);
        }

        fn forbidden_counts_after_ack(&self) -> [usize; 11] {
            let ack = self
                .operations
                .iter()
                .position(|operation| *operation == Operation::DisableAck)
                .expect("disable acknowledgment recorded");
            let forbidden = [
                Operation::KmsRecovery,
                Operation::KmsRestore,
                Operation::AtomicCommit,
                Operation::LegacyCommit,
                Operation::PageflipDrain,
                Operation::PageflipSubmit,
                Operation::ScanoutPresent,
                Operation::ExplicitSyncNotifier,
                Operation::FramebufferRemove,
                Operation::CursorDisable,
                Operation::CursorRecover,
            ];
            let mut counts = [0; 11];
            for operation in &self.operations[ack + 1..] {
                if let Some(index) = forbidden.iter().position(|item| item == operation) {
                    counts[index] += 1;
                }
            }
            counts
        }
    }

    impl NativeSessionIo for Recorder {
        fn observe(&mut self, operation: NativeIoOperation) {
            self.native_io.record(operation);
        }

        fn suspend_input(&mut self) -> NativeResult<()> {
            self.push(Operation::InputSuspend);
            Ok(())
        }
        fn park_explicit_sync(&mut self) -> NativeResult<()> {
            self.push(Operation::ExplicitSyncPark);
            Ok(())
        }
        fn quiesce_render_worker(&mut self) -> NativeResult<()> {
            self.push(Operation::RenderWorkerQuiesce);
            Ok(())
        }
        fn quiesce_kms_worker(&mut self) -> NativeResult<()> {
            self.push(Operation::KmsWorkerQuiesce);
            Ok(())
        }
        fn join_kms_worker(&mut self) -> NativeResult<()> {
            self.push(Operation::KmsWorkerJoin);
            Ok(())
        }
        fn quarantine_pageflip(&mut self) -> NativeResult<()> {
            self.push(Operation::PageflipQuarantine);
            Ok(())
        }
        fn unregister_drm_source(&mut self) -> NativeResult<()> {
            self.push(Operation::DrmUnregister);
            Ok(())
        }
        fn retire_hardware_cursor_for_session(&mut self) -> NativeResult<()> {
            self.push(Operation::CursorSessionRetire);
            Ok(())
        }
        fn recover_kms_pipeline(&mut self) -> NativeResult<()> {
            self.push(Operation::KmsRecovery);
            if self.recovery_fails {
                Err(io::Error::other("injected recovery failure").into())
            } else {
                Ok(())
            }
        }
        fn abort_recovery_for_session_suspend(&mut self) -> NativeResult<()> {
            self.push(Operation::RecoveryAbort);
            Ok(())
        }
        fn retire_quarantined_pageflip(&mut self) -> NativeResult<NativeSessionRecoveryProgress> {
            if self.recovery_completed {
                return Err(io::Error::other("duplicate suspended recovery retirement").into());
            }
            self.push(Operation::PageflipRetire);
            if self.suspended_fence_query_fails {
                return Err(io::Error::other("injected suspended fence query failure").into());
            }
            if self.suspended_fences_remaining > 0 {
                Ok(NativeSessionRecoveryProgress::WaitingForSuspendedFence)
            } else {
                self.recovery_completed = true;
                Ok(NativeSessionRecoveryProgress::Complete)
            }
        }
        fn register_suspended_recovery_fence(
            &mut self,
        ) -> NativeResult<NativeSessionRecoveryFenceRegistration> {
            self.push(Operation::SuspendedFenceWatch);
            self.suspended_fence_watch_count += 1;
            if self.suspended_fence_signaled_during_registration {
                self.suspended_fences_remaining = 0;
                return Ok(NativeSessionRecoveryFenceRegistration::AlreadySignaled);
            }
            Ok(NativeSessionRecoveryFenceRegistration::Registered)
        }
        fn rearm_explicit_sync(&mut self) -> NativeResult<()> {
            self.push(Operation::ExplicitSyncRearm);
            Ok(())
        }
        fn recover_hardware_cursor(&mut self) -> NativeResult<()> {
            self.push(Operation::CursorRecover);
            Ok(())
        }
        fn register_drm_source(&mut self) -> NativeResult<()> {
            self.push(Operation::DrmRegister);
            Ok(())
        }
        fn rebind_render_generation(&mut self) -> NativeResult<()> {
            self.native_io
                .record(NativeIoOperation::RenderWorkerRebindAcknowledged);
            Ok(())
        }
        fn rearm_scheduler(&mut self) -> NativeResult<()> {
            self.push(Operation::SchedulerRearm);
            Ok(())
        }
        fn resume_input(&mut self) -> NativeResult<()> {
            self.push(Operation::InputResume);
            Ok(())
        }
        fn progress_wayland(&mut self) -> NativeResult<()> {
            self.push(Operation::WaylandProgress);
            Ok(())
        }
        fn discard_input(&mut self) -> NativeResult<()> {
            self.push(Operation::InputDiscard);
            Ok(())
        }
        fn disarm_drm_destructors(&mut self) {
            self.push(Operation::DestructorDisarm);
        }
    }

    fn quiesce_without_seat(recorder: &mut Recorder) {
        recorder.push(Operation::SeatDispatch);
        quiesce_and_acknowledge(recorder, |io| {
            io.observe(NativeIoOperation::SeatDisableAcknowledged);
            io.push(Operation::DisableAck);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn session_recovery_keeps_logical_output_id_when_drm_generation_changes() {
        let output_id = OutputId::from_raw(7).expect("nonzero output id");
        let old_drm_generation = DrmSessionGeneration::new(41).unwrap();
        let new_drm_generation = DrmSessionGeneration::new(42).unwrap();
        let recovery = PendingSessionRecovery {
            output_id,
            scanout: NativeScanoutRecovery::Dumb(FramebufferId::new(1).unwrap()),
            drm_session_generation: new_drm_generation,
            output_epoch: OutputEpochId::initial().next(),
            cursor: crate::native_output::presentation::plane::PresentedCursorState::hidden(),
        };

        assert_eq!(recovery.output_id, output_id);
        assert_eq!(recovery.output_id.get(), 7);
        assert_eq!(old_drm_generation.get(), 41);
        assert_eq!(recovery.drm_session_generation, new_drm_generation);
        assert_ne!(old_drm_generation, recovery.drm_session_generation);
        assert_ne!(OutputEpochId::initial(), recovery.output_epoch);
        validate_pending_session_recovery_output(output_id, recovery.output_id)
            .expect("matching logical output survives a DRM generation change");

        let wrong_output_id = OutputId::from_raw(8).expect("nonzero output id");
        assert!(validate_pending_session_recovery_output(output_id, wrong_output_id).is_err());
    }

    #[test]
    fn disable_orders_quiesce_before_acknowledgment() {
        let mut recorder = Recorder::default();
        quiesce_without_seat(&mut recorder);

        assert_eq!(
            recorder.operations,
            vec![
                Operation::SeatDispatch,
                Operation::InputSuspend,
                Operation::ExplicitSyncPark,
                Operation::RenderWorkerQuiesce,
                Operation::KmsWorkerQuiesce,
                Operation::KmsWorkerJoin,
                Operation::PageflipQuarantine,
                Operation::DrmUnregister,
                Operation::CursorSessionRetire,
                Operation::DisableAck,
            ]
        );
    }

    #[test]
    fn session_suspend_retires_cursor_without_physical_clear() {
        let mut recorder = Recorder::default();
        quiesce_without_seat(&mut recorder);

        assert!(
            recorder
                .operations
                .contains(&Operation::CursorSessionRetire)
        );
        assert!(!recorder.operations.contains(&Operation::CursorDisable));
    }

    #[test]
    fn callback_return_precedes_runtime_session_io_in_backend_neutral_model() {
        let mut recorder = Recorder::default();
        recorder.push(Operation::SeatDisableCallback);
        recorder.push(Operation::PreRevokeKmsQuiesce);
        recorder.push(Operation::SeatDisableCallbackReturned);
        quiesce_without_seat(&mut recorder);

        let pre_revoke = recorder
            .operations
            .iter()
            .position(|operation| *operation == Operation::PreRevokeKmsQuiesce)
            .unwrap();
        let callback_returned = recorder
            .operations
            .iter()
            .position(|operation| *operation == Operation::SeatDisableCallbackReturned)
            .unwrap();
        let runtime_suspend = recorder
            .operations
            .iter()
            .position(|operation| *operation == Operation::InputSuspend)
            .unwrap();

        assert!(pre_revoke < callback_returned);
        assert!(callback_returned < runtime_suspend);
        assert!(!recorder.operations.contains(&Operation::CursorDisable));
    }

    #[test]
    fn suspended_wakeups_and_destruction_perform_zero_native_output_io() {
        let mut recorder = Recorder::default();
        quiesce_without_seat(&mut recorder);
        service_suspended_sources(
            &mut recorder,
            NativeSuspendedReadiness {
                wayland: true,
                input: true,
                drm: true,
                timer: true,
                explicit_sync: true,
                redraw: true,
                cursor: true,
            },
        )
        .unwrap();
        teardown_without_drm_io(&mut recorder);

        assert_eq!(recorder.forbidden_counts_after_ack(), [0; 11]);
        assert!(recorder.operations.contains(&Operation::WaylandProgress));
        assert!(recorder.operations.contains(&Operation::InputDiscard));
        assert_eq!(
            recorder.operations.last(),
            Some(&Operation::DestructorDisarm)
        );
        assert!(!recorder.operations.contains(&Operation::RawInputAction));

        let ack = recorder
            .native_io
            .operations()
            .iter()
            .position(|operation| *operation == NativeIoOperation::SeatDisableAcknowledged)
            .expect("native I/O recorder must observe disable acknowledgment");
        assert!(
            recorder.native_io.operations()[ack + 1..]
                .iter()
                .all(|operation| {
                    !matches!(
                        operation,
                        NativeIoOperation::KmsRecovery
                            | NativeIoOperation::KmsRestore
                            | NativeIoOperation::AtomicCommit
                            | NativeIoOperation::LegacyCommit
                            | NativeIoOperation::PageflipDrain
                            | NativeIoOperation::PageflipSubmit
                            | NativeIoOperation::ScanoutPresent
                            | NativeIoOperation::ExplicitSyncNotifier
                            | NativeIoOperation::HardwareCursorDrm
                    )
                })
        );
    }

    #[test]
    fn suspended_shutdown_disarms_all_forbidden_destructor_io() {
        let forbidden = Rc::new(RefCell::new([0; 11]));
        let mut resources = DestructionRecorder {
            armed: true,
            forbidden: Rc::clone(&forbidden),
        };

        teardown_without_drm_io(&mut resources);
        drop(resources);

        assert_eq!(*forbidden.borrow(), [0; 11]);
    }

    #[test]
    fn synchronous_recovery_precedes_input_resume() {
        let mut recorder = Recorder::default();
        recover_native_output(&mut recorder).unwrap();

        let recovery = recorder
            .operations
            .iter()
            .position(|op| *op == Operation::KmsRecovery)
            .unwrap();
        let resume = recorder
            .operations
            .iter()
            .position(|op| *op == Operation::InputResume)
            .unwrap();
        assert!(recovery < resume);
        assert!(!recorder.operations.contains(&Operation::PageflipQuarantine));
        assert!(!recorder.operations.contains(&Operation::PageflipSubmit));

        let baseline = recorder
            .native_io
            .operations()
            .iter()
            .position(|operation| *operation == NativeIoOperation::PresentedPlaneRebase)
            .expect("recovery must observe its physical baseline barrier");
        let rearm = recorder
            .native_io
            .operations()
            .iter()
            .position(|operation| *operation == NativeIoOperation::ExplicitSyncRearm)
            .expect("recovery must observe explicit-sync rearm");
        let renderer_rebind = recorder
            .native_io
            .operations()
            .iter()
            .position(|operation| *operation == NativeIoOperation::RenderWorkerRebindAcknowledged)
            .expect("recovery must acknowledge renderer generation rebind");
        assert!(baseline < rearm);
        assert!(renderer_rebind < rearm);
        assert!(
            rearm
                < recorder
                    .native_io
                    .operations()
                    .iter()
                    .position(|operation| *operation == NativeIoOperation::SchedulerRearm)
                    .expect("scheduler must rearm after the renderer is coherent")
        );
    }

    #[test]
    fn unsignaled_suspended_fence_keeps_resume_pending_instead_of_failing() {
        let mut lifecycle = NativeSessionLifecycle::default();
        lifecycle.begin_for_event(NativeSeatEvent::Disabled);
        lifecycle.finish_suspend();
        assert_eq!(
            lifecycle.begin_for_event(NativeSeatEvent::Enabled),
            Some(NativeSessionTransition::BeginResume)
        );
        let mut recorder = Recorder {
            suspended_fences_remaining: 1,
            ..Default::default()
        };

        assert_eq!(
            recover_native_output(&mut recorder).unwrap(),
            NativeSessionRecoveryProgress::WaitingForSuspendedFence
        );
        assert_eq!(lifecycle.state(), NativeSessionState::Resuming);
        assert!(!recorder.operations.contains(&Operation::InputResume));
        assert_eq!(recorder.suspended_fence_watch_count, 1);
        assert!(!recorder.operations.contains(&Operation::PageflipSubmit));
        assert!(!recorder.operations.contains(&Operation::ScanoutPresent));
    }

    #[test]
    fn disable_while_resume_waits_aborts_recovery_before_acknowledging_suspend() {
        let mut lifecycle = NativeSessionLifecycle::default();
        lifecycle.begin_for_event(NativeSeatEvent::Disabled);
        lifecycle.finish_suspend();
        lifecycle.begin_for_event(NativeSeatEvent::Enabled);
        let mut recorder = Recorder {
            suspended_fences_remaining: 1,
            ..Default::default()
        };
        assert_eq!(
            recover_native_output(&mut recorder).unwrap(),
            NativeSessionRecoveryProgress::WaitingForSuspendedFence
        );

        abort_native_output_recovery_for_suspend(&mut recorder).unwrap();
        recorder.observe(NativeIoOperation::SeatDisableAcknowledged);
        recorder.push(Operation::DisableAck);
        lifecycle.finish_resume_abort_for_suspend();

        assert_eq!(lifecycle.state(), NativeSessionState::Suspended);
        assert_eq!(
            recorder
                .operations
                .iter()
                .filter(|operation| **operation == Operation::DisableAck)
                .count(),
            1
        );
        assert!(recorder.operations.contains(&Operation::RecoveryAbort));
        assert!(!recorder.operations.contains(&Operation::InputResume));
        assert!(!recorder.operations.contains(&Operation::SchedulerRearm));
        assert!(!recorder.operations.contains(&Operation::DrmRegister));
        assert!(!recorder.operations.contains(&Operation::ExplicitSyncRearm));
        assert_eq!(
            recorder
                .operations
                .iter()
                .filter(|operation| **operation == Operation::PageflipRetire)
                .count(),
            1
        );
        let abort = recorder
            .native_io
            .operations()
            .iter()
            .position(|operation| *operation == NativeIoOperation::SessionRecoveryAbort)
            .unwrap();
        let ack = recorder
            .native_io
            .operations()
            .iter()
            .position(|operation| *operation == NativeIoOperation::SeatDisableAcknowledged)
            .unwrap();
        assert!(abort < ack);
    }

    #[test]
    fn aborted_resume_can_start_a_fresh_recovery_without_double_retirement() {
        let mut lifecycle = NativeSessionLifecycle::default();
        lifecycle.begin_for_event(NativeSeatEvent::Disabled);
        lifecycle.finish_suspend();
        lifecycle.begin_for_event(NativeSeatEvent::Enabled);
        let mut recorder = Recorder {
            suspended_fences_remaining: 1,
            ..Default::default()
        };

        assert_eq!(
            recover_native_output(&mut recorder).unwrap(),
            NativeSessionRecoveryProgress::WaitingForSuspendedFence
        );
        abort_native_output_recovery_for_suspend(&mut recorder).unwrap();
        recorder.push(Operation::DisableAck);
        lifecycle.finish_resume_abort_for_suspend();
        assert_eq!(lifecycle.state(), NativeSessionState::Suspended);

        lifecycle.begin_for_event(NativeSeatEvent::Enabled);
        recorder.suspended_fences_remaining = 0;
        assert_eq!(
            recover_native_output(&mut recorder).unwrap(),
            NativeSessionRecoveryProgress::Complete
        );
        lifecycle.finish_resume();

        assert_eq!(lifecycle.state(), NativeSessionState::Active);
        assert_eq!(
            recorder
                .operations
                .iter()
                .filter(|operation| **operation == Operation::InputResume)
                .count(),
            1
        );
        assert_eq!(
            recorder
                .operations
                .iter()
                .filter(|operation| **operation == Operation::PageflipRetire)
                .count(),
            2
        );
    }

    #[test]
    fn already_signaled_recovery_fence_completes_during_watch_installation() {
        let mut recorder = Recorder {
            suspended_fences_remaining: 1,
            suspended_fence_signaled_during_registration: true,
            ..Default::default()
        };

        assert_eq!(
            recover_native_output(&mut recorder).unwrap(),
            NativeSessionRecoveryProgress::Complete
        );
        assert!(recorder.operations.contains(&Operation::ExplicitSyncRearm));
        assert_eq!(recorder.operations.last(), Some(&Operation::InputResume));
    }

    #[test]
    fn suspended_recovery_waits_for_each_fence_before_rebinding_generation() {
        let mut lifecycle = NativeSessionLifecycle::default();
        lifecycle.begin_for_event(NativeSeatEvent::Disabled);
        lifecycle.finish_suspend();
        lifecycle.begin_for_event(NativeSeatEvent::Enabled);
        let mut recorder = Recorder {
            suspended_fences_remaining: 2,
            ..Default::default()
        };

        assert_eq!(
            recover_native_output(&mut recorder).unwrap(),
            NativeSessionRecoveryProgress::WaitingForSuspendedFence
        );
        assert_eq!(recorder.suspended_fence_watch_count, 1);
        assert!(!recorder.operations.contains(&Operation::ExplicitSyncRearm));
        assert!(!lifecycle.permits_output());

        recorder.suspended_fences_remaining = 1;
        assert_eq!(
            continue_native_output_recovery(&mut recorder).unwrap(),
            NativeSessionRecoveryProgress::WaitingForSuspendedFence
        );
        assert_eq!(recorder.suspended_fence_watch_count, 2);
        assert!(!recorder.operations.contains(&Operation::InputResume));

        recorder.suspended_fences_remaining = 0;
        assert_eq!(
            continue_native_output_recovery(&mut recorder).unwrap(),
            NativeSessionRecoveryProgress::Complete
        );
        lifecycle.finish_resume();
        assert!(lifecycle.permits_output());
        assert_eq!(recorder.operations.last(), Some(&Operation::InputResume));
        assert!(recorder.operations.contains(&Operation::ExplicitSyncRearm));
    }

    #[test]
    fn duplicate_suspended_recovery_wake_cannot_retire_again() {
        let mut recorder = Recorder::default();
        assert_eq!(
            recover_native_output(&mut recorder).unwrap(),
            NativeSessionRecoveryProgress::Complete
        );
        let retirements = recorder
            .operations
            .iter()
            .filter(|operation| **operation == Operation::PageflipRetire)
            .count();

        assert!(continue_native_output_recovery(&mut recorder).is_err());
        assert_eq!(
            recorder
                .operations
                .iter()
                .filter(|operation| **operation == Operation::PageflipRetire)
                .count(),
            retirements
        );
    }

    #[test]
    fn suspended_fence_query_error_remains_fatal() {
        let mut recorder = Recorder {
            suspended_fence_query_fails: true,
            ..Default::default()
        };

        assert!(recover_native_output(&mut recorder).is_err());
        assert!(!recorder.operations.contains(&Operation::InputResume));
        assert!(!recorder.operations.contains(&Operation::ExplicitSyncRearm));
    }

    #[test]
    fn recovery_failure_never_resumes_input_or_scheduler() {
        let mut recorder = Recorder {
            recovery_fails: true,
            ..Default::default()
        };
        assert!(recover_native_output(&mut recorder).is_err());

        assert!(!recorder.operations.contains(&Operation::InputResume));
        assert!(!recorder.operations.contains(&Operation::SchedulerRearm));
    }

    #[test]
    fn lifecycle_becomes_active_only_after_recorded_recovery_and_input_resume() {
        let mut lifecycle = NativeSessionLifecycle::default();
        let mut recorder = Recorder::default();
        lifecycle.begin_for_event(NativeSeatEvent::Disabled);
        quiesce_without_seat(&mut recorder);
        lifecycle.finish_suspend();
        lifecycle.begin_for_event(NativeSeatEvent::Enabled);

        recover_native_output(&mut recorder).unwrap();
        assert!(!lifecycle.permits_output());
        lifecycle.finish_resume();

        assert!(lifecycle.permits_output());
        assert_eq!(recorder.operations.last(), Some(&Operation::InputResume));
    }

    #[test]
    fn lifecycle_recovery_failure_remains_non_active_with_input_suspended() {
        let mut lifecycle = NativeSessionLifecycle::default();
        lifecycle.begin_for_event(NativeSeatEvent::Disabled);
        lifecycle.finish_suspend();
        lifecycle.begin_for_event(NativeSeatEvent::Enabled);
        let mut recorder = Recorder {
            recovery_fails: true,
            ..Default::default()
        };

        assert!(recover_native_output(&mut recorder).is_err());
        lifecycle.fail_resume();

        assert!(!lifecycle.permits_output());
        assert!(!recorder.operations.contains(&Operation::InputResume));
    }

    #[test]
    fn runtime_owned_lifecycle_is_independent_of_managed_input_backend_kind() {
        for (input_preference, input_kind) in [
            (
                NativeInputBackendPreference::LibseatLibinputUdev,
                NativeInputBackendKind::LibseatLibinputUdev,
            ),
            (
                NativeInputBackendPreference::DirectLibinputUdev,
                NativeInputBackendKind::DirectLibinputUdev,
            ),
            (
                NativeInputBackendPreference::RawEvdev,
                NativeInputBackendKind::RawEvdev,
            ),
        ] {
            let input_plan = NativeInputBackendPlan::choose(NativeInputBackendChoice {
                preference: input_preference,
                libseat_available: true,
                libinput_available: true,
                raw_evdev_available: true,
            });
            assert_eq!(input_plan.primary, input_kind);
            let drm_plan = NativeDrmBackendPlan::choose(NativeDrmBackendChoice {
                preference: NativeDrmBackendPreference::Auto,
                seat_available: true,
            });
            assert_eq!(drm_plan.primary, NativeDrmBackendKind::Libseat);
            assert!(drm_plan.fallbacks.is_empty());

            let mut recorder = Recorder::default();
            quiesce_without_seat(&mut recorder);
            assert!(
                recorder.operations.contains(&Operation::DisableAck),
                "managed lifecycle was not consumed for {}",
                input_kind.as_str()
            );
        }
    }

    #[test]
    fn native_io_recorder_preserves_cross_subsystem_operation_order() {
        let mut recorder = NativeIoRecorder::default();
        recorder.record(NativeIoOperation::SeatDispatch);
        recorder.record(NativeIoOperation::InputSuspend);
        recorder.record(NativeIoOperation::KmsRecovery);
        recorder.record(NativeIoOperation::InputResume);

        assert_eq!(
            recorder.operations(),
            &[
                NativeIoOperation::SeatDispatch,
                NativeIoOperation::InputSuspend,
                NativeIoOperation::KmsRecovery,
                NativeIoOperation::InputResume,
            ]
        );
    }
}
