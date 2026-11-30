use super::*;

impl NativeFramePacing {
    pub(crate) fn note_render_decision(
        &mut self,
        pacing_mode: NativeOutputPacingMode,
        render_ahead: bool,
    ) {
        if !self.enabled {
            return;
        }
        match (pacing_mode, render_ahead) {
            (NativeOutputPacingMode::ReactiveDouble, false) => {
                self.reactive_double_frames += 1;
            }
            (NativeOutputPacingMode::PredictiveTriple, true) => {
                self.predictive_triple_frames += 1;
                self.render_ahead_attempts += 1;
                self.predictive_render_ahead_attempts += 1;
            }
            (NativeOutputPacingMode::ReactiveDouble, true) => {
                self.multiple_deadline_owner_violation_count += 1;
            }
            (NativeOutputPacingMode::PredictiveTriple, false) => {
                self.predictive_triple_frames += 1;
            }
        }
        // A scheduler decision is not yet a render attempt. Keep the active
        // frame unowned until the caller has passed all recoverable
        // no-visual-change and submit-window exits.
        self.active_origin = PreparedFrameOrigin::Normal;
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn begin_render_attempt(
        &mut self,
        pacing_mode: NativeOutputPacingMode,
        render_ahead: bool,
    ) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        if self.render_worker_owner.is_some() {
            return Err("render attempt started while a prior render worker owns the active frame");
        }
        let origin = match (pacing_mode, render_ahead) {
            (NativeOutputPacingMode::ReactiveDouble, false) => PreparedFrameOrigin::ReactiveDouble,
            (NativeOutputPacingMode::PredictiveTriple, true) => PreparedFrameOrigin::PredictiveO1,
            (NativeOutputPacingMode::ReactiveDouble, true) => PreparedFrameOrigin::ReactiveDouble,
            (NativeOutputPacingMode::PredictiveTriple, false) => PreparedFrameOrigin::Normal,
        };
        if origin == PreparedFrameOrigin::PredictiveO1 {
            self.active
                .ok_or("Predictive O1 render started without an active frame")?;
        } else {
            self.active
                .ok_or("render attempt started without an active pacing owner")?;
        }
        // A render attempt may legitimately reuse the active logical pacing
        // ID while an older KMS worker submission is still in flight. The old
        // ticket remains valid, but its lane affiliation must not follow the
        // new attempt. Validate the new owner before changing that sidecar.
        self.active_worker_reservation_id = None;
        if origin == PreparedFrameOrigin::PredictiveO1 {
            let attempt_id = self.predictive_o1_attempt_ids.next();
            self.predictive_o1_lifecycle.insert(attempt_id)?;
            self.active_predictive_attempt = Some(attempt_id);
            self.predictive_o1_created = self.predictive_o1_created.saturating_add(1);
            self.note_predictive_unbound_created();
        }
        self.active_origin = origin;
        Ok(())
    }

    /// Pin the real ACTIVE owner across asynchronous render-worker execution.
    /// Cancellation requests are deferred until the worker reports whether it
    /// produced a physical frame or safely abandoned the attempt.
    pub(crate) fn mark_render_worker_dispatched(&mut self) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        let owner = self
            .active
            .ok_or("render worker dispatched without an active pacing owner")?;
        if self.render_worker_owner.is_some() {
            return Err("render worker already owns an active pacing frame");
        }
        self.render_worker_owner = Some(owner);
        Ok(())
    }

    /// End a dispatched render attempt which produced no physical READY frame.
    /// Callers may then use the normal cancellation path for its ACTIVE owner.
    pub(crate) fn finish_render_worker_without_frame(&mut self) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        let owner = self
            .render_worker_owner
            .ok_or("render worker completion has no pacing owner")?;
        if self.active != Some(owner) {
            return Err("render worker completion no longer owns the active pacing frame");
        }
        self.render_worker_owner = None;
        Ok(())
    }

    /// Transfer a pinned render-worker owner into pacing READY after its exact
    /// physical output identity has been bound.
    pub(crate) fn finish_render_worker_with_ready_frame(
        &mut self,
        now_ns: u64,
        waits_for_target: bool,
    ) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        let owner = self
            .render_worker_owner
            .ok_or("render worker READY handoff has no pinned pacing owner")?;
        if self.active != Some(owner) {
            return Err("render worker READY handoff no longer owns the active pacing frame");
        }
        if self.active_physical_identity.is_none() {
            return Err("render worker READY handoff has no bound physical output identity");
        }
        self.render_worker_owner = None;
        self.note_ready_frame(now_ns, waits_for_target);
        Ok(())
    }

    /// Test-facing compatibility wrapper for the old combined operation.
    #[cfg(test)]
    pub(crate) fn note_render_started(
        &mut self,
        pacing_mode: NativeOutputPacingMode,
        render_ahead: bool,
    ) -> Result<(), &'static str> {
        self.note_render_decision(pacing_mode, render_ahead);
        self.begin_render_attempt(pacing_mode, render_ahead)
    }

    /// Drop a queued visual decision which never reached a backend render.
    ///
    /// Production callers use this for no-primary-work and recoverable
    /// submit-window exits. A pre-physical lifecycle should not exist here,
    /// but terminalizing one defensively keeps the bounded ledger exact if a
    /// future caller accidentally moves admission earlier again.
    pub(super) fn clear_unsubmitted_render(&mut self, terminal: PredictiveReadyTerminal) {
        if !self.enabled {
            return;
        }
        if let Some(owner) = self.render_worker_owner {
            self.log(
                "render_worker_owner_cancellation_deferred",
                vec![frame_id_field(Some(owner))],
            );
            return;
        }
        if let Some(identity) =
            lifecycle_identity(self.active_predictive_attempt, self.active_physical_key)
        {
            self.terminalize_predictive_frame(identity, terminal);
        }
        self.active = None;
        self.active_worker_reservation_id = None;
        self.active_predictive_attempt = None;
        self.active_physical_identity = None;
        self.active_physical_key = None;
        self.active_origin = PreparedFrameOrigin::Normal;
        self.active_queued_frame_id = None;
        self.active_queued_ns = None;
    }

    pub(crate) fn cancel_unsubmitted_render(&mut self) {
        self.clear_unsubmitted_render(PredictiveReadyTerminal::Failed);
    }

    pub(crate) fn complete_unsubmitted_render_without_visual_change(&mut self) {
        self.clear_unsubmitted_render(PredictiveReadyTerminal::OtherSafeAbandonment);
    }
    pub(crate) fn note_submit(
        &mut self,
        token: u64,
        now_ns: u64,
        ready_submit: bool,
        pacing_mode: NativeOutputPacingMode,
    ) {
        if !self.enabled {
            return;
        }
        let current_id = if ready_submit {
            self.ready
        } else {
            self.active
        };
        if ready_submit {
            self.note_ready_submit_timing(current_id, now_ns, None);
            self.ready_worker_reservation_id = None;
        } else {
            self.clear_active_worker_timing_for_frame(current_id);
            self.active_worker_reservation_id = None;
        }
        let (id, physical_identity, predictive_attempt_id, physical_key) = if ready_submit {
            (
                self.ready.take(),
                self.ready_physical_identity.take(),
                self.ready_predictive_attempt.take(),
                self.ready_physical_key.take(),
            )
        } else {
            (
                self.active.take(),
                self.active_physical_identity.take(),
                self.active_predictive_attempt.take(),
                self.active_physical_key.take(),
            )
        };
        if !ready_submit {
            self.active_origin = PreparedFrameOrigin::Normal;
        }
        self.note_submit_frame(
            id,
            physical_identity,
            predictive_attempt_id,
            physical_key,
            token,
            now_ns,
            ready_submit,
            pacing_mode,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn note_submit_frame(
        &mut self,
        id: Option<NativeOutputFrameId>,
        physical_identity: Option<OutputFrameIdentitySnapshot>,
        predictive_attempt_id: Option<PredictiveO1AttemptId>,
        physical_key: Option<OutputFrameKey>,
        token: u64,
        now_ns: u64,
        ready_submit: bool,
        pacing_mode: NativeOutputPacingMode,
    ) {
        if ready_submit {
            self.ready_submit_count += 1;
            if predictive_attempt_id.is_some() {
                self.predictive_ready_submits += 1;
                if let Some(identity) = lifecycle_identity(predictive_attempt_id, physical_key)
                    && self.note_predictive_stage(identity, PredictiveO1Stage::Submitted)
                {
                    self.predictive_ready_submitted =
                        self.predictive_ready_submitted.saturating_add(1);
                }
            }
        }
        if !ready_submit
            && let Some(identity) = lifecycle_identity(predictive_attempt_id, physical_key)
        {
            self.note_predictive_stage(identity, PredictiveO1Stage::Submitted);
        }
        if pacing_mode == NativeOutputPacingMode::ReactiveDouble && !ready_submit {
            self.reactive_double_immediate_submits += 1;
        }
        let predictive_attempt_id_value = predictive_attempt_id.map(|attempt| attempt.get());
        self.pending = id;
        self.pending_predictive_attempt = predictive_attempt_id;
        self.pending_physical_identity = physical_identity;
        self.pending_physical_key = physical_key;
        self.pending_token = id.map(|_| token);
        self.log(
            "submit",
            vec![
                frame_id_field(id),
                PacingField::option_u64("predictive_attempt_id", predictive_attempt_id_value),
                PacingField::option_u64(
                    "output_frame_id",
                    physical_identity.map(|identity| identity.frame_id),
                ),
                PacingField::u64("pageflip_token", token),
                PacingField::u64("submit_ns", now_ns),
                PacingField::bool("ready_submit", ready_submit),
            ],
        );
    }
}
