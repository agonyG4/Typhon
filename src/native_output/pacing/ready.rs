use super::*;

impl NativeFramePacing {
    pub(crate) fn note_render_ahead_ready(&mut self, now_ns: u64) {
        self.note_ready_frame(now_ns, true);
    }

    pub(crate) fn note_predictive_unbound_created(&mut self) {
        if self.enabled {
            self.predictive_unbound_created = self.predictive_unbound_created.saturating_add(1);
        }
    }

    #[allow(clippy::collapsible_if)]
    pub(crate) fn note_predictive_unbound_ready(&mut self) {
        if self.enabled {
            self.predictive_unbound_ready = self.predictive_unbound_ready.saturating_add(1);
            if let Some(identity) =
                lifecycle_identity(self.ready_predictive_attempt, self.ready_physical_key)
            {
                if self.predictive_o1_lifecycle.contains_identity(identity) {
                    self.note_predictive_stage(identity, PredictiveO1Stage::ReadyUnbound);
                }
            }
        }
    }

    #[allow(clippy::collapsible_if)]
    pub(crate) fn note_predictive_binding_after_render_completion(
        &mut self,
        advanced_intervals: u64,
    ) {
        if !self.enabled {
            return;
        }
        self.predictive_bound_after_render_completion = self
            .predictive_bound_after_render_completion
            .saturating_add(1);
        self.predictive_binding_advanced_intervals = self
            .predictive_binding_advanced_intervals
            .saturating_add(advanced_intervals);
        if let Some(identity) =
            lifecycle_identity(self.ready_predictive_attempt, self.ready_physical_key)
        {
            if self.predictive_o1_lifecycle.contains_identity(identity) {
                self.note_predictive_stage(identity, PredictiveO1Stage::Bound);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn note_predictive_unbound_abandoned_identity(&mut self, frame_id: Option<u64>) {
        if self.enabled {
            self.note_predictive_terminal_exact(
                frame_id,
                PredictiveReadyTerminal::AbandonedIdentity,
            );
        }
    }

    pub(crate) fn note_predictive_unbound_abandoned_identity_physical(
        &mut self,
        identity: Option<OutputFrameIdentitySnapshot>,
    ) {
        if self.enabled {
            self.note_predictive_terminal_physical(
                identity,
                PredictiveReadyTerminal::AbandonedIdentity,
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn note_predictive_unbound_abandoned_generation(&mut self, frame_id: Option<u64>) {
        if self.enabled {
            self.note_predictive_terminal_exact(
                frame_id,
                PredictiveReadyTerminal::AbandonedGeneration,
            );
        }
    }

    pub(crate) fn note_predictive_unbound_abandoned_generation_physical(
        &mut self,
        identity: Option<OutputFrameIdentitySnapshot>,
    ) {
        if self.enabled {
            self.note_predictive_terminal_physical(
                identity,
                PredictiveReadyTerminal::AbandonedGeneration,
            );
        }
    }

    pub(crate) fn note_ready_frame(&mut self, now_ns: u64, _waits_for_target: bool) {
        if !self.enabled {
            return;
        }
        if let Some(identity) =
            lifecycle_identity(self.active_predictive_attempt, self.active_physical_key)
            && !self
                .predictive_o1_lifecycle
                .has_observed_stage(identity, PredictiveO1Stage::RenderReady)
        {
            self.note_render_ready();
        }
        let ready = self.active.take();
        let predictive_attempt = self.active_predictive_attempt.take();
        let origin = std::mem::take(&mut self.active_origin);
        let physical_identity = self.active_physical_identity.take();
        let physical_key = self.active_physical_key.take();
        self.ready_worker_reservation_id = self.active_worker_reservation_id.take();
        if origin == PreparedFrameOrigin::PredictiveO1 && predictive_attempt.is_some() {
            self.predictive_ready_created = self.predictive_ready_created.saturating_add(1);
            self.ready_waiting_started_ns = None;
            self.ready_waiting_frame_id = None;
        } else {
            self.normal_ready_wait_count += 1;
            self.ready_waiting_for_target_count += 1;
            self.ready_waiting_started_ns = Some(now_ns);
            self.ready_waiting_frame_id = ready;
        }
        self.ready = ready;
        self.ready_predictive_attempt = predictive_attempt;
        self.ready_physical_identity = physical_identity;
        self.ready_physical_key = physical_key;
        self.active_queued_frame_id = None;
        self.active_queued_ns = None;
        self.log(
            "ready_queued",
            vec![
                frame_id_field(self.ready),
                PacingField::option_u64(
                    "predictive_attempt_id",
                    self.ready_predictive_attempt.map(|attempt| attempt.get()),
                ),
                PacingField::option_u64(
                    "output_frame_id",
                    self.ready_physical_identity
                        .map(|identity| identity.frame_id),
                ),
                PacingField::u64("render_end_ns", now_ns),
            ],
        );
    }

    pub(crate) fn note_ready_pull_in_attempt(&mut self) {
        if self.enabled {
            self.ready_pull_in_attempts = self.ready_pull_in_attempts.saturating_add(1);
        }
    }

    pub(crate) fn note_ready_pull_in_rejected_too_late(&mut self) {
        if self.enabled {
            self.ready_pull_in_rejected_too_late =
                self.ready_pull_in_rejected_too_late.saturating_add(1);
        }
    }

    pub(crate) fn note_ready_pull_in_rejected_owned(&mut self) {
        if self.enabled {
            self.ready_pull_in_rejected_owned = self.ready_pull_in_rejected_owned.saturating_add(1);
        }
    }

    pub(crate) fn note_ready_pull_in_rejected_identity(&mut self) {
        if self.enabled {
            self.ready_pull_in_rejected_identity =
                self.ready_pull_in_rejected_identity.saturating_add(1);
        }
    }

    pub(crate) fn note_ready_pull_in_success(
        &mut self,
        old_target: PresentationTarget,
        new_target: PresentationTarget,
    ) {
        if !self.enabled {
            return;
        }
        let advanced_intervals = old_target
            .physical_claim()
            .sequence
            .saturating_sub(new_target.physical_claim().sequence);
        self.ready_pull_in_successes = self.ready_pull_in_successes.saturating_add(1);
        self.ready_waiting_for_target_count = self.ready_waiting_for_target_count.saturating_sub(1);
        self.ready_pull_in_advanced_intervals = self
            .ready_pull_in_advanced_intervals
            .saturating_add(advanced_intervals);
        self.log(
            "ready_target_pull_in",
            vec![
                PacingField::u64("old_target_sequence", old_target.sequence),
                PacingField::u64("new_target_sequence", new_target.sequence),
                PacingField::u64("advanced_intervals", advanced_intervals),
                PacingField::u64(
                    "old_target_presentation_ns",
                    old_target.presentation_time.get(),
                ),
                PacingField::u64(
                    "new_target_presentation_ns",
                    new_target.presentation_time.get(),
                ),
            ],
        );
    }

    pub(crate) fn abandon_ready_frame(&mut self) -> bool {
        self.retire_ready_frame(PredictiveReadyTerminal::OvertakenReady)
    }

    pub(super) fn retire_ready_after_session_recovery(&mut self) {
        self.retire_ready_frame(PredictiveReadyTerminal::OtherSafeAbandonment);
    }

    fn retire_ready_frame(&mut self, terminal: PredictiveReadyTerminal) -> bool {
        if !self.enabled {
            return true;
        }
        let Some(frame_id) = self.ready.take() else {
            return false;
        };
        let _physical_identity = self.ready_physical_identity.take();
        let predictive_attempt = self.ready_predictive_attempt.take();
        let physical_key = self.ready_physical_key.take();
        if let Some(identity) = lifecycle_identity(predictive_attempt, physical_key) {
            self.terminalize_predictive_frame(identity, terminal);
        }
        self.clear_ready_waiting_timing(Some(frame_id));
        self.log(
            "ready_frame_abandoned",
            vec![frame_id_field(Some(frame_id))],
        );
        true
    }
}
