use super::*;

impl NativeFramePacing {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn note_worker_submit(
        &mut self,
        token: u64,
        now_ns: u64,
        ready_submit: bool,
        pacing_mode: NativeOutputPacingMode,
    ) {
        self.note_submit(token, now_ns, ready_submit, pacing_mode);
    }

    pub(crate) fn reserve_worker_submission(
        &mut self,
        ready_submit: bool,
    ) -> Result<Option<WorkerPacingTicket>, &'static str> {
        if !self.enabled {
            return Ok(None);
        }
        if self.worker_reservation.is_some() {
            return Err("worker pacing reservation is already queued");
        }
        let Some(frame_id) = self.worker_submission_frame(ready_submit) else {
            return Ok(None);
        };
        let (physical_identity, physical_key, predictive_attempt_id) = if ready_submit {
            (
                self.ready_physical_identity,
                self.ready_physical_key,
                self.ready_predictive_attempt,
            )
        } else {
            (
                self.active_physical_identity,
                self.active_physical_key,
                self.active_predictive_attempt,
            )
        };
        let ticket = WorkerPacingTicket {
            reservation_id: self.worker_reservation_ids.next(),
            frame_id,
            ready_submit,
            physical_identity,
            physical_key,
            predictive_attempt_id,
        };
        self.worker_reservation = Some(ticket);
        if ready_submit {
            self.ready_worker_reservation_id = Some(ticket.reservation_id());
        } else {
            self.active_worker_reservation_id = Some(ticket.reservation_id());
        }
        if let Some(identity) = lifecycle_identity(predictive_attempt_id, physical_key) {
            self.note_predictive_stage(identity, PredictiveO1Stage::WorkerQueued);
        }
        self.log("worker_pacing_reserved", Self::worker_ticket_fields(ticket));
        Ok(Some(ticket))
    }

    fn validate_worker_ticket_physical_identity(
        &self,
        ticket: WorkerPacingTicket,
        expected_identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        if !self.enabled {
            return Err("cannot validate a worker ticket for disabled frame pacing");
        }
        if self.worker_reservation != Some(ticket) {
            return Err("worker pacing reservation is not live");
        }
        let expected_key = OutputFrameKey::from(&expected_identity);
        if ticket.physical_identity() != Some(expected_identity)
            || ticket.physical_key() != Some(expected_key)
        {
            return Err("worker pacing ticket does not match queued physical identity");
        }
        Ok(())
    }

    pub(crate) fn validate_worker_queued_physical_owner(
        &self,
        ticket: WorkerPacingTicket,
        expected_identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        self.validate_worker_ticket_physical_identity(ticket, expected_identity)?;
        // `ready_submit` is frozen origin metadata for submit accounting,
        // cancellation, and reversible replan. Both ACTIVE-origin and
        // READY-origin tickets may own a WORKER_QUEUED physical capability;
        // the ticket's exact physical identity and key above establish that
        // ownership even if a later render advances either pacing lane.
        if let Some(attempt_id) = ticket.predictive_attempt_id() {
            self.predictive_o1_lifecycle
                .validate_worker_physical_state(attempt_id, expected_identity)?;
        }
        Ok(())
    }

    pub(crate) fn validate_optional_worker_queued_physical_owner(
        &self,
        ticket: Option<WorkerPacingTicket>,
        expected_identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        if !self.enabled && ticket.is_none() {
            return Ok(());
        }
        let ticket = ticket.ok_or("worker-queued physical owner has no pacing reservation")?;
        self.validate_worker_queued_physical_owner(ticket, expected_identity)
    }

    pub(crate) fn validate_kernel_submitted_physical_owner(
        &self,
        expected_identity: OutputFrameIdentitySnapshot,
        token: u64,
    ) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        if self.pending.is_none()
            || self.pending_physical_identity != Some(expected_identity)
            || self.pending_physical_key != Some(OutputFrameKey::from(&expected_identity))
            || self.pending_token != Some(token)
        {
            return Err("kernel-submitted physical owner disagrees with pacing pending lane");
        }
        if let Some(attempt_id) = self.pending_predictive_attempt {
            self.predictive_o1_lifecycle
                .validate_submitted_physical_state(attempt_id, expected_identity)?;
        }
        Ok(())
    }

    fn worker_submission_frame(&self, ready_submit: bool) -> Option<NativeOutputFrameId> {
        if ready_submit {
            self.ready
        } else {
            self.active
        }
    }

    pub(super) fn clear_active_worker_timing_for_frame(
        &mut self,
        frame_id: Option<NativeOutputFrameId>,
    ) {
        if self.active_queued_frame_id == frame_id {
            self.active_queued_frame_id = None;
            self.active_queued_ns = None;
        }
    }

    pub(super) fn clear_ready_waiting_timing(&mut self, frame_id: Option<NativeOutputFrameId>) {
        if self.ready_waiting_frame_id == frame_id {
            self.ready_waiting_frame_id = None;
            self.ready_waiting_started_ns = None;
        }
    }

    pub(super) fn note_ready_submit_timing(
        &mut self,
        frame_id: Option<NativeOutputFrameId>,
        now_ns: u64,
        reservation_id: Option<WorkerPacingReservationId>,
    ) {
        let owns_timing = match reservation_id {
            Some(reservation_id) => self.ready_worker_reservation_id == Some(reservation_id),
            None => {
                self.ready_worker_reservation_id.is_none()
                    && self.ready_waiting_frame_id == frame_id
            }
        };
        if owns_timing {
            if let Some(started_at) = self.ready_waiting_started_ns.take() {
                self.ready_waiting_for_target
                    .record(now_ns.saturating_sub(started_at) / 1_000);
            }
            self.ready_waiting_frame_id = None;
        }
    }

    fn take_worker_submission(
        &mut self,
        ticket: WorkerPacingTicket,
    ) -> Result<WorkerPacingTicket, &'static str> {
        let Some(reservation) = self.worker_reservation else {
            self.log(
                "worker_pacing_reservation_stale",
                vec![
                    PacingField::u64(
                        "returned_worker_pacing_reservation_id",
                        ticket.reservation_id().get(),
                    ),
                    PacingField::none("current_worker_pacing_reservation_id"),
                    frame_id_field(Some(ticket.frame_id())),
                ],
            );
            return Err("worker pacing reservation does not match queued state");
        };
        if reservation.reservation_id() != ticket.reservation_id() {
            self.log(
                "worker_pacing_reservation_stale",
                vec![
                    PacingField::u64(
                        "returned_worker_pacing_reservation_id",
                        ticket.reservation_id().get(),
                    ),
                    PacingField::u64(
                        "current_worker_pacing_reservation_id",
                        reservation.reservation_id().get(),
                    ),
                    frame_id_field(Some(ticket.frame_id())),
                ],
            );
            return Err("worker pacing reservation does not match queued state");
        }

        let reservation_id = reservation.reservation_id();
        let active_owned = self.active_worker_reservation_id == Some(reservation_id);
        let ready_owned = self.ready_worker_reservation_id == Some(reservation_id);
        self.worker_reservation = None;
        if active_owned {
            self.active_worker_reservation_id = None;
            self.active = None;
            self.active_predictive_attempt = None;
            self.active_physical_identity = None;
            self.active_physical_key = None;
            self.active_queued_frame_id = None;
            self.active_queued_ns = None;
        }
        if ready_owned {
            self.ready_worker_reservation_id = None;
            self.ready = None;
            self.ready_predictive_attempt = None;
            self.ready_physical_identity = None;
            self.ready_physical_key = None;
            self.ready_waiting_frame_id = None;
            self.ready_waiting_started_ns = None;
        }
        Ok(reservation)
    }

    pub(crate) fn cancel_worker_submission(&mut self, ticket: Option<WorkerPacingTicket>) -> bool {
        if !self.enabled {
            return true;
        }
        let Some(ticket) = ticket else {
            return true;
        };
        let reservation = match self.take_worker_submission(ticket) {
            Ok(reservation) => reservation,
            Err(_) => return false,
        };
        if let Some(identity) = lifecycle_identity(
            reservation.predictive_attempt_id(),
            reservation.physical_key(),
        ) {
            self.terminalize_predictive_frame(identity, PredictiveReadyTerminal::Failed);
        }
        self.log(
            "worker_submit_cancelled",
            Self::worker_ticket_fields(reservation),
        );
        true
    }

    pub(crate) fn validate_worker_submission_replan(
        &self,
        ticket: WorkerPacingTicket,
        expected_identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        self.validate_worker_ticket_physical_identity(ticket, expected_identity)
            .map_err(|_| "worker pacing reservation does not match re-plan physical identity")?;
        let expected_key = OutputFrameKey::from(&expected_identity);
        let reservation_id = ticket.reservation_id();
        if ticket.ready_submit() {
            if self.ready_worker_reservation_id != Some(reservation_id)
                || self.ready != Some(ticket.frame_id())
                || self.ready_physical_identity != Some(expected_identity)
                || self.ready_physical_key != Some(expected_key)
                || self.active_worker_reservation_id == Some(reservation_id)
            {
                return Err("READY pacing owner does not match re-plan ticket");
            }
        } else if self.active_worker_reservation_id != Some(reservation_id)
            || self.active != Some(ticket.frame_id())
            || self.active_physical_identity != Some(expected_identity)
            || self.active_physical_key != Some(expected_key)
            || self.ready_worker_reservation_id == Some(reservation_id)
            || self.ready.is_some()
            || self.ready_physical_identity.is_some()
            || self.ready_physical_key.is_some()
            || self.ready_worker_reservation_id.is_some()
        {
            return Err("ACTIVE pacing owner or READY destination does not match re-plan ticket");
        }
        Ok(())
    }

    pub(crate) fn validate_optional_worker_submission_replan(
        &self,
        ticket: Option<WorkerPacingTicket>,
        expected_identity: OutputFrameIdentitySnapshot,
        ready_submit: bool,
    ) -> Result<(), &'static str> {
        match ticket {
            Some(ticket) if ticket.ready_submit() == ready_submit => {
                self.validate_worker_submission_replan(ticket, expected_identity)
            }
            Some(_) => Err("worker pacing origin does not match re-plan job"),
            None if !self.enabled && self.worker_reservation.is_none() => Ok(()),
            None => Err("explicit worker re-plan is missing its pacing ticket"),
        }
    }

    pub(crate) fn replan_worker_submission(
        &mut self,
        ticket: WorkerPacingTicket,
        expected_identity: OutputFrameIdentitySnapshot,
        now_ns: u64,
    ) -> Result<(), &'static str> {
        self.validate_worker_submission_replan(ticket, expected_identity)?;
        self.worker_reservation = None;
        if ticket.ready_submit() {
            self.ready_worker_reservation_id = None;
        } else {
            self.active_worker_reservation_id = None;
            self.note_ready_frame(now_ns, false);
        }
        let mut fields = Self::worker_ticket_fields(ticket);
        fields.push(PacingField::u64("replan_ns", now_ns));
        self.log("worker_submission_replanned", fields);
        Ok(())
    }

    pub(crate) fn replan_optional_worker_submission(
        &mut self,
        ticket: Option<WorkerPacingTicket>,
        expected_identity: OutputFrameIdentitySnapshot,
        ready_submit: bool,
        now_ns: u64,
    ) -> Result<(), &'static str> {
        self.validate_optional_worker_submission_replan(ticket, expected_identity, ready_submit)?;
        if let Some(ticket) = ticket {
            self.replan_worker_submission(ticket, expected_identity, now_ns)?;
        }
        Ok(())
    }

    /// Release a reservation when worker admission did not move the physical
    /// READY frame. Preserve the exact active/READY pacing owner for retry.
    pub(crate) fn defer_worker_submission(&mut self, ticket: Option<WorkerPacingTicket>) -> bool {
        if !self.enabled {
            return true;
        }
        let Some(ticket) = ticket else {
            return true;
        };
        let Some(reservation) = self.worker_reservation else {
            return false;
        };
        if reservation.reservation_id() != ticket.reservation_id() {
            return false;
        }
        self.worker_reservation = None;
        if self.active_worker_reservation_id == Some(ticket.reservation_id()) {
            self.active_worker_reservation_id = None;
        }
        if self.ready_worker_reservation_id == Some(ticket.reservation_id()) {
            self.ready_worker_reservation_id = None;
        }
        self.log(
            "worker_admission_deferred",
            Self::worker_ticket_fields(ticket),
        );
        true
    }

    pub(crate) fn abandon_worker_submission(&mut self, ticket: Option<WorkerPacingTicket>) -> bool {
        if !self.enabled {
            return true;
        }
        let Some(ticket) = ticket else {
            return true;
        };
        let reservation = match self.take_worker_submission(ticket) {
            Ok(reservation) => reservation,
            Err(_) => return false,
        };
        if let Some(identity) = lifecycle_identity(
            reservation.predictive_attempt_id(),
            reservation.physical_key(),
        ) {
            self.terminalize_predictive_frame(
                identity,
                PredictiveReadyTerminal::OtherSafeAbandonment,
            );
        }
        self.log(
            "worker_submit_uncertain_abandoned",
            Self::worker_ticket_fields(reservation),
        );
        true
    }

    pub(crate) fn note_worker_submit_exact(
        &mut self,
        ticket: Option<WorkerPacingTicket>,
        token: u64,
        now_ns: u64,
        pacing_mode: NativeOutputPacingMode,
    ) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        let Some(ticket) = ticket else {
            return Ok(());
        };
        if ticket.ready_submit() {
            self.note_ready_submit_timing(
                Some(ticket.frame_id()),
                now_ns,
                Some(ticket.reservation_id()),
            );
        }
        let reservation = self.take_worker_submission(ticket)?;
        self.log(
            "worker_pacing_submitted",
            Self::worker_ticket_fields(reservation),
        );
        self.note_submit_frame(
            Some(reservation.frame_id()),
            reservation.physical_identity(),
            reservation.predictive_attempt_id(),
            reservation.physical_key(),
            token,
            now_ns,
            reservation.ready_submit(),
            pacing_mode,
        );
        Ok(())
    }

    fn worker_ticket_fields(ticket: WorkerPacingTicket) -> Vec<PacingField> {
        vec![
            PacingField::u64(
                "worker_pacing_reservation_id",
                ticket.reservation_id().get(),
            ),
            frame_id_field(Some(ticket.frame_id())),
            PacingField::bool("ready_submit", ticket.ready_submit()),
            PacingField::option_u64(
                "predictive_attempt_id",
                ticket.predictive_attempt_id().map(|attempt| attempt.get()),
            ),
            PacingField::option_u64(
                "output_frame_id",
                ticket.physical_identity().map(|identity| identity.frame_id),
            ),
        ]
    }

    pub(crate) fn abandon_pending_submission(&mut self, token: u64) -> bool {
        if self.pending_token != Some(token) {
            return false;
        }
        if let Some(identity) =
            lifecycle_identity(self.pending_predictive_attempt, self.pending_physical_key)
        {
            self.terminalize_predictive_frame(
                identity,
                PredictiveReadyTerminal::OtherSafeAbandonment,
            );
        }
        self.pending = None;
        self.pending_predictive_attempt = None;
        self.pending_physical_identity = None;
        self.pending_physical_key = None;
        self.pending_token = None;
        self.log(
            "worker_submit_abandoned",
            vec![PacingField::u64("pageflip_token", token)],
        );
        true
    }
}
