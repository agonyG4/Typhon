use super::*;

impl NativeFramePacing {
    /// Transfer a predictive attempt from the scheduler namespace to the
    /// exact output frame created by the physical scanout backend.
    pub(crate) fn bind_physical_output_frame(
        &mut self,
        physical_identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        let physical_key = OutputFrameKey::from(&physical_identity);
        if self.active.is_none() {
            return Err("physical output frame has no active pacing owner");
        }
        if self
            .render_worker_owner
            .is_some_and(|owner| self.active != Some(owner))
        {
            return Err("physical output frame does not match its render-worker pacing owner");
        }
        if self
            .active_physical_identity
            .is_some_and(|identity| identity != physical_identity)
        {
            return Err("active pacing owner is already bound to another physical frame");
        }
        if self.active_origin == PreparedFrameOrigin::PredictiveO1 {
            let attempt_id = self
                .active_predictive_attempt
                .ok_or("Predictive O1 physical frame has no active attempt")?;
            self.predictive_o1_lifecycle
                .bind(attempt_id, physical_identity)?;
            self.log(
                "predictive_attempt_bound",
                vec![
                    PacingField::u64("predictive_attempt_id", attempt_id.get()),
                    PacingField::u64("output_frame_id", physical_identity.frame_id),
                    PacingField::u64("transaction_id", physical_identity.transaction_id.get()),
                    PacingField::u64(
                        "protocol_batch_id",
                        physical_identity.protocol_batch_id.get(),
                    ),
                    PacingField::u64("pool_generation", physical_identity.pool_generation),
                    PacingField::u64("render_generation", physical_identity.render_generation),
                ],
            );
        }
        self.active_physical_identity = Some(physical_identity);
        self.active_physical_key = Some(physical_key);
        Ok(())
    }

    pub(crate) fn prepare_unsubmitted_physical_metadata_rebase(
        &self,
        old_identity: OutputFrameIdentitySnapshot,
        new_identity: OutputFrameIdentitySnapshot,
        advanced_intervals: u64,
    ) -> Result<PreparedUnsubmittedPhysicalMetadataRebase, &'static str> {
        let old_key = OutputFrameKey::from(&old_identity);
        if old_key != OutputFrameKey::from(&new_identity) {
            return Err("physical metadata rebase changed OutputFrameKey");
        }
        if !matches!(
            old_identity.reservation,
            crate::native_output::presentation::transaction::FramePresentationReservation::DeferredO1(_)
        ) || !matches!(
            new_identity.reservation,
            crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(_)
        )
        {
            return Err("physical metadata rebase requires DeferredO1 to Fixed");
        }
        if !self.enabled {
            return Ok(PreparedUnsubmittedPhysicalMetadataRebase {
                old_identity,
                new_identity,
                predictive_attempt_id: None,
                advanced_intervals,
            });
        }
        if self.ready.is_none()
            || self.ready_physical_identity != Some(old_identity)
            || self.ready_physical_key != Some(old_key)
        {
            return Err("physical metadata rebase source is not the live READY pacing lane");
        }
        if self.active_physical_identity.is_some()
            || self.pending_physical_identity.is_some_and(|identity| {
                OutputFrameKey::from(&identity) == old_key
                    || identity.frame_id >= old_identity.frame_id
            })
        {
            return Err("physical metadata rebase conflicts with another physical frame");
        }
        if self.worker_reservation.is_some()
            || self.ready_worker_reservation_id.is_some()
            || self.active_worker_reservation_id.is_some()
        {
            return Err("worker pacing ticket exists before DeferredO1 metadata rebase");
        }
        let attempt_id = self
            .ready_predictive_attempt
            .ok_or("DeferredO1 READY has no live Predictive O1 attempt")?;
        self.predictive_o1_lifecycle
            .validate_physical_metadata_rebase(attempt_id, old_identity, new_identity)?;
        Ok(PreparedUnsubmittedPhysicalMetadataRebase {
            old_identity,
            new_identity,
            predictive_attempt_id: Some(attempt_id),
            advanced_intervals,
        })
    }

    pub(crate) fn commit_unsubmitted_physical_metadata_rebase(
        &mut self,
        prepared: PreparedUnsubmittedPhysicalMetadataRebase,
    ) {
        if !self.enabled {
            return;
        }
        let attempt_id = prepared
            .predictive_attempt_id
            .expect("enabled metadata rebase was preflighted with a Predictive O1 attempt");
        let key = OutputFrameKey::from(&prepared.old_identity);
        debug_assert_eq!(self.ready_physical_identity, Some(prepared.old_identity));
        debug_assert_eq!(self.ready_physical_key, Some(key));
        debug_assert_eq!(self.ready_predictive_attempt, Some(attempt_id));
        debug_assert!(self.worker_reservation.is_none());
        debug_assert!(self.ready_worker_reservation_id.is_none());
        debug_assert!(self.active_worker_reservation_id.is_none());

        self.ready_physical_identity = Some(prepared.new_identity);
        self.ready_physical_key = Some(key);
        self.predictive_o1_lifecycle
            .commit_physical_metadata_rebase(
                attempt_id,
                prepared.old_identity,
                prepared.new_identity,
            );
        self.predictive_o1_bound = self.predictive_o1_bound.saturating_add(1);
        self.predictive_bound_after_predecessor_pageflip = self
            .predictive_bound_after_predecessor_pageflip
            .saturating_add(1);
        self.predictive_binding_advanced_intervals = self
            .predictive_binding_advanced_intervals
            .saturating_add(prepared.advanced_intervals);
        self.log(
            "predictive_physical_metadata_rebased",
            vec![
                PacingField::u64("predictive_attempt_id", attempt_id.get()),
                PacingField::u64("output_frame_id", prepared.new_identity.frame_id),
                PacingField::u64("transaction_id", prepared.new_identity.transaction_id.get()),
                PacingField::u64("advanced_intervals", prepared.advanced_intervals),
            ],
        );
    }

    /// Unlike O1 this handoff neither creates nor settles a predictive
    /// attempt. The logical READY owner and its physical key are unchanged.
    pub(crate) fn prepare_vrr_physical_metadata_rebase(
        &self,
        old_identity: OutputFrameIdentitySnapshot,
        new_identity: OutputFrameIdentitySnapshot,
    ) -> Result<PreparedVrrPhysicalMetadataRebase, &'static str> {
        use crate::native_output::presentation::transaction::FramePresentationReservation;
        let key = OutputFrameKey::from(&old_identity);
        if key != OutputFrameKey::from(&new_identity) {
            return Err("VRR metadata rebase changed the physical frame key");
        }
        let (
            FramePresentationReservation::DeferredVrr(intent),
            FramePresentationReservation::Variable(bound),
        ) = (old_identity.reservation, new_identity.reservation)
        else {
            return Err("VRR metadata rebase requires an unbound variable successor");
        };
        let predecessor = intent.predecessor();
        let id = bound.opportunity().id();
        if id.clock_generation() != predecessor.opportunity.clock_generation()
            || predecessor.opportunity.sequence().checked_add(1) != Some(id.sequence())
        {
            return Err("VRR metadata rebase has an unrelated opportunity");
        }
        if self.enabled
            && (self.ready.is_none()
                || self.ready_physical_identity != Some(old_identity)
                || self.ready_physical_key != Some(key)
                || self.ready_predictive_attempt.is_some()
                || self.ready_worker_reservation_id.is_some()
                || self
                    .active_physical_identity
                    .is_some_and(|identity| OutputFrameKey::from(&identity) == key)
                || self
                    .pending_physical_identity
                    .is_some_and(|identity| OutputFrameKey::from(&identity) == key)
                || self
                    .worker_reservation
                    .is_some_and(|ticket| ticket.physical_key() == Some(key)))
        {
            return Err("VRR metadata rebase source is not an exclusive READY owner");
        }
        Ok(PreparedVrrPhysicalMetadataRebase {
            old_identity,
            new_identity,
        })
    }

    pub(crate) fn commit_vrr_physical_metadata_rebase(
        &mut self,
        prepared: PreparedVrrPhysicalMetadataRebase,
    ) {
        if !self.enabled {
            return;
        }
        debug_assert_eq!(self.ready_physical_identity, Some(prepared.old_identity));
        debug_assert_eq!(
            self.ready_physical_key,
            Some(OutputFrameKey::from(&prepared.old_identity))
        );
        debug_assert!(self.ready_predictive_attempt.is_none());
        self.ready_physical_identity = Some(prepared.new_identity);
    }

    pub(crate) fn prepare_fixed_target_physical_metadata_rebase(
        &self,
        old_identity: OutputFrameIdentitySnapshot,
        new_identity: OutputFrameIdentitySnapshot,
    ) -> Result<PreparedFixedTargetPhysicalMetadataRebase, &'static str> {
        let key = OutputFrameKey::from(&old_identity);
        if key != OutputFrameKey::from(&new_identity) {
            return Err("Fixed target metadata rebase changed OutputFrameKey");
        }
        let (
            crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(
                old_target,
            ),
            crate::native_output::presentation::transaction::FramePresentationReservation::Fixed(
                new_target,
            ),
        ) = (old_identity.reservation, new_identity.reservation)
        else {
            return Err("Fixed target metadata rebase requires Fixed reservations");
        };
        if !old_target.is_binding() || !new_target.is_binding() || old_target == new_target {
            return Err("Fixed target metadata rebase requires distinct binding targets");
        }
        if !self.enabled {
            return Ok(PreparedFixedTargetPhysicalMetadataRebase {
                old_identity,
                new_identity,
                lane: UnsubmittedPhysicalFrameLane::Untracked,
                predictive_attempt_id: None,
            });
        }

        let ready_matches =
            self.ready.is_some() && self.ready_physical_identity == Some(old_identity);
        let active_matches =
            self.active.is_some() && self.active_physical_identity == Some(old_identity);
        if ready_matches == active_matches {
            return Err("Fixed target metadata source is not one exact pacing owner");
        }
        let lane = if ready_matches {
            UnsubmittedPhysicalFrameLane::Ready
        } else {
            UnsubmittedPhysicalFrameLane::Active
        };
        if (lane == UnsubmittedPhysicalFrameLane::Ready
            && self
                .active_physical_identity
                .is_some_and(|identity| OutputFrameKey::from(&identity) == key))
            || (lane == UnsubmittedPhysicalFrameLane::Active
                && self
                    .ready_physical_identity
                    .is_some_and(|identity| OutputFrameKey::from(&identity) == key))
        {
            return Err("Fixed target metadata source has a conflicting pacing lane owner");
        }
        let owner_key = match lane {
            UnsubmittedPhysicalFrameLane::Ready => self.ready_physical_key,
            UnsubmittedPhysicalFrameLane::Active => self.active_physical_key,
            UnsubmittedPhysicalFrameLane::Untracked => None,
        };
        if owner_key != Some(key) {
            return Err("Fixed target metadata source does not match the pacing owner key");
        }
        if self
            .pending_physical_identity
            .is_some_and(|identity| OutputFrameKey::from(&identity) == key)
        {
            return Err("Fixed target metadata source is also owned by a pending frame");
        }
        if self
            .worker_reservation
            .is_some_and(|ticket| ticket.physical_key() == Some(key))
            || match lane {
                UnsubmittedPhysicalFrameLane::Ready => self.ready_worker_reservation_id.is_some(),
                UnsubmittedPhysicalFrameLane::Active => self.active_worker_reservation_id.is_some(),
                UnsubmittedPhysicalFrameLane::Untracked => false,
            }
        {
            return Err("worker pacing reservation owns the Fixed target metadata source");
        }

        let predictive_attempt_id = match lane {
            UnsubmittedPhysicalFrameLane::Ready => self.ready_predictive_attempt,
            UnsubmittedPhysicalFrameLane::Active => self.active_predictive_attempt,
            UnsubmittedPhysicalFrameLane::Untracked => None,
        };
        if let Some(attempt_id) = predictive_attempt_id {
            self.predictive_o1_lifecycle
                .validate_fixed_target_metadata_rebase(attempt_id, old_identity, new_identity)?;
        }
        Ok(PreparedFixedTargetPhysicalMetadataRebase {
            old_identity,
            new_identity,
            lane,
            predictive_attempt_id,
        })
    }

    pub(crate) fn commit_fixed_target_physical_metadata_rebase(
        &mut self,
        prepared: PreparedFixedTargetPhysicalMetadataRebase,
    ) {
        let key = OutputFrameKey::from(&prepared.old_identity);
        match prepared.lane {
            UnsubmittedPhysicalFrameLane::Ready => {
                debug_assert_eq!(self.ready_physical_identity, Some(prepared.old_identity));
                debug_assert_eq!(self.ready_physical_key, Some(key));
                debug_assert!(self.ready_worker_reservation_id.is_none());
                debug_assert_eq!(
                    self.ready_predictive_attempt,
                    prepared.predictive_attempt_id
                );
                self.ready_physical_identity = Some(prepared.new_identity);
            }
            UnsubmittedPhysicalFrameLane::Active => {
                debug_assert_eq!(self.active_physical_identity, Some(prepared.old_identity));
                debug_assert_eq!(self.active_physical_key, Some(key));
                debug_assert!(self.active_worker_reservation_id.is_none());
                debug_assert_eq!(
                    self.active_predictive_attempt,
                    prepared.predictive_attempt_id
                );
                self.active_physical_identity = Some(prepared.new_identity);
            }
            UnsubmittedPhysicalFrameLane::Untracked => return,
        }
        debug_assert!(
            !self
                .worker_reservation
                .is_some_and(|ticket| ticket.physical_key() == Some(key))
        );
        debug_assert!(
            !self
                .pending_physical_identity
                .is_some_and(|identity| OutputFrameKey::from(&identity) == key)
        );
        if let Some(attempt_id) = prepared.predictive_attempt_id {
            self.predictive_o1_lifecycle
                .commit_fixed_target_metadata_rebase(
                    attempt_id,
                    prepared.old_identity,
                    prepared.new_identity,
                );
        }
    }

    #[allow(dead_code, reason = "Reserved for alternate runtime paths")]
    pub(crate) fn rebase_unsubmitted_physical_metadata(
        &mut self,
        old_identity: OutputFrameIdentitySnapshot,
        new_identity: OutputFrameIdentitySnapshot,
        advanced_intervals: u64,
    ) -> Result<(), &'static str> {
        let prepared = self.prepare_unsubmitted_physical_metadata_rebase(
            old_identity,
            new_identity,
            advanced_intervals,
        )?;
        self.commit_unsubmitted_physical_metadata_rebase(prepared);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn bind_predictive_o1(
        &mut self,
        physical_identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        self.bind_physical_output_frame(physical_identity)
    }

    pub(crate) fn unsubmitted_physical_identity(&self) -> Option<OutputFrameIdentitySnapshot> {
        self.ready_physical_identity
            .or(self.active_physical_identity)
    }

    pub(crate) fn unsubmitted_physical_frame_lane(
        &self,
        physical_identity: OutputFrameIdentitySnapshot,
    ) -> Option<UnsubmittedPhysicalFrameLane> {
        if !self.enabled {
            return Some(UnsubmittedPhysicalFrameLane::Untracked);
        }
        if self.ready.is_some() && self.ready_physical_identity == Some(physical_identity) {
            return Some(UnsubmittedPhysicalFrameLane::Ready);
        }
        if self.active.is_some() && self.active_physical_identity == Some(physical_identity) {
            return Some(UnsubmittedPhysicalFrameLane::Active);
        }
        None
    }

    pub(crate) fn active_physical_identity(&self) -> Option<OutputFrameIdentitySnapshot> {
        self.active_physical_identity
    }

    pub(crate) fn validate_physical_ready_owner(
        &self,
        physical_identity: OutputFrameIdentitySnapshot,
    ) -> bool {
        if !self.enabled {
            return true;
        }
        let ready_match =
            self.ready.is_some() && self.ready_physical_identity == Some(physical_identity);
        let active_match =
            self.active.is_some() && self.active_physical_identity == Some(physical_identity);
        let ready_mismatch =
            self.ready.is_some() && self.ready_physical_identity != Some(physical_identity);
        !(ready_mismatch || (!ready_match && !active_match))
    }

    pub(crate) fn has_unbound_ready_owner(&self) -> bool {
        self.ready.is_some() && self.ready_physical_identity.is_none()
    }

    pub(crate) fn has_unsettled_output_frame_ownership(&self) -> bool {
        self.enabled
            && (self.active.is_some()
                || self.ready.is_some()
                || self.pending.is_some()
                || self.worker_reservation.is_some()
                || self.render_worker_owner.is_some())
    }

    /// Called only after the session recovery modeset, suspended GPU fences,
    /// worker joins, and output transaction retirement have completed.
    /// Logical owners are not a substitute for physical buffer ownership.
    pub(crate) fn retire_after_session_recovery(&mut self) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        // A live render worker is never legal at this boundary.
        if self.render_worker_owner.is_some() {
            return Err("session recovery still owns a render worker frame");
        }
        if self.pending.is_some() != self.pending_token.is_some() {
            return Err("session recovery pending frame/token mismatch");
        }
        if let Some(ticket) = self.worker_reservation
            && !self.abandon_worker_submission(Some(ticket))
        {
            return Err("session recovery could not retire worker pacing reservation");
        }
        if let Some(token) = self.pending_token
            && !self.abandon_pending_submission(token)
        {
            return Err("session recovery could not retire pending pacing frame");
        }
        if self.ready.is_some() {
            self.retire_ready_after_session_recovery();
        }
        if self.active.is_some() {
            self.complete_unsubmitted_render_without_visual_change();
        }
        if self.has_unsettled_output_frame_ownership()
            || self.active_physical_identity.is_some()
            || self.ready_physical_identity.is_some()
            || self.pending_physical_identity.is_some()
            || self.active_worker_reservation_id.is_some()
            || self.ready_worker_reservation_id.is_some()
        {
            return Err("session recovery retained pacing ownership");
        }
        Ok(())
    }

    pub(crate) fn rebase_after_output_epoch(&mut self) {
        debug_assert!(
            !self.has_unsettled_output_frame_ownership(),
            "output epoch rebase requires every old pacing owner to be terminal"
        );
        self.active_physical_identity = None;
        self.active_physical_key = None;
        self.ready_physical_identity = None;
        self.ready_physical_key = None;
        self.pending_physical_identity = None;
        self.pending_physical_key = None;
        self.last_prediction = None;
    }

    pub(crate) fn terminalize_unsubmitted_physical_frame(
        &mut self,
        physical_identity: OutputFrameIdentitySnapshot,
    ) -> Result<(), &'static str> {
        if !self.enabled {
            return Ok(());
        }
        if self.render_worker_owner.is_some() {
            return Err("render worker still owns the active pacing frame");
        }
        if self.ready_physical_identity == Some(physical_identity) {
            return self
                .abandon_ready_frame()
                .then_some(())
                .ok_or("physical READY frame has no pacing READY owner");
        }
        if self.active_physical_identity == Some(physical_identity) && self.active.is_some() {
            self.clear_unsubmitted_render(PredictiveReadyTerminal::OtherSafeAbandonment);
            return Ok(());
        }
        Err("physical READY frame has no matching active or READY pacing owner")
    }

    pub(crate) fn active_predictive_attempt_id(&self) -> Option<PredictiveO1AttemptId> {
        (self.active_origin == PreparedFrameOrigin::PredictiveO1)
            .then_some(self.active_predictive_attempt)
            .flatten()
    }

    pub(crate) const fn ready_predictive_attempt_id(&self) -> Option<PredictiveO1AttemptId> {
        self.ready_predictive_attempt
    }

    pub(crate) const fn ready_worker_submission_reserved(&self) -> bool {
        self.ready_worker_reservation_id.is_some()
    }

    #[cfg(test)]
    pub(crate) const fn ready_physical_key(&self) -> Option<OutputFrameKey> {
        self.ready_physical_key
    }

    #[cfg(test)]
    pub(crate) fn predictive_o1_active_entries_for_test(&self) -> u64 {
        self.predictive_o1_lifecycle.active_entries()
    }

    #[cfg(test)]
    pub(crate) fn predictive_o1_physical_identity_for_test(
        &self,
        attempt_id: PredictiveO1AttemptId,
    ) -> Option<OutputFrameIdentitySnapshot> {
        self.predictive_o1_lifecycle
            .physical_identity_for_attempt(attempt_id)
    }
}
