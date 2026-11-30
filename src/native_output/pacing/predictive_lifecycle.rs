use super::*;

impl NativeFramePacing {
    pub(super) fn note_predictive_stage(
        &mut self,
        identity: PredictiveO1LifecycleIdentity,
        stage: PredictiveO1Stage,
    ) -> bool {
        match self.predictive_o1_lifecycle.record_stage(identity, stage) {
            PredictiveO1StageRecord::Accepted => {}
            PredictiveO1StageRecord::Duplicate => {
                self.predictive_o1_stale_stage_events =
                    self.predictive_o1_stale_stage_events.saturating_add(1);
                return false;
            }
            PredictiveO1StageRecord::Missing => {
                self.predictive_o1_stale_stage_events =
                    self.predictive_o1_stale_stage_events.saturating_add(1);
                return false;
            }
            PredictiveO1StageRecord::Invalid => {
                self.predictive_o1_invalid_stage_transitions = self
                    .predictive_o1_invalid_stage_transitions
                    .saturating_add(1);
                self.terminalize_predictive_frame(identity, PredictiveReadyTerminal::InvalidStage);
                return false;
            }
        }
        match stage {
            PredictiveO1Stage::Rendering => {}
            PredictiveO1Stage::RenderReady => {
                self.predictive_o1_render_ready = self.predictive_o1_render_ready.saturating_add(1);
            }
            PredictiveO1Stage::ReadyUnbound => {
                self.predictive_o1_ready_unbound =
                    self.predictive_o1_ready_unbound.saturating_add(1);
            }
            PredictiveO1Stage::Bound => {
                self.predictive_o1_bound = self.predictive_o1_bound.saturating_add(1);
            }
            PredictiveO1Stage::WorkerQueued => {
                self.predictive_o1_worker_queued =
                    self.predictive_o1_worker_queued.saturating_add(1);
            }
            PredictiveO1Stage::Submitted => {
                self.predictive_o1_submitted = self.predictive_o1_submitted.saturating_add(1);
            }
            PredictiveO1Stage::Presented => {
                self.predictive_o1_presented = self.predictive_o1_presented.saturating_add(1);
            }
        }
        true
    }

    pub(crate) fn note_render_ready(&mut self) {
        if !self.enabled {
            return;
        }
        let Some(identity) =
            lifecycle_identity(self.active_predictive_attempt, self.active_physical_key)
        else {
            return;
        };
        if self.note_predictive_stage(identity, PredictiveO1Stage::RenderReady) {
            self.predictive_render_ahead_ready =
                self.predictive_render_ahead_ready.saturating_add(1);
            self.render_ahead_successes = self.render_ahead_successes.saturating_add(1);
        }
    }

    pub(super) fn terminalize_predictive_frame(
        &mut self,
        identity: PredictiveO1LifecycleIdentity,
        terminal: PredictiveReadyTerminal,
    ) -> bool {
        if !self.predictive_o1_lifecycle.remove(identity) {
            return false;
        }
        match terminal {
            PredictiveReadyTerminal::Presented => {
                // Presented is counted at the physical pageflip stage.
            }
            PredictiveReadyTerminal::AbandonedIdentity => {
                self.predictive_unbound_abandoned_identity =
                    self.predictive_unbound_abandoned_identity.saturating_add(1);
                self.predictive_o1_abandoned_identity =
                    self.predictive_o1_abandoned_identity.saturating_add(1);
            }
            PredictiveReadyTerminal::AbandonedGeneration => {
                self.predictive_unbound_abandoned_generation = self
                    .predictive_unbound_abandoned_generation
                    .saturating_add(1);
                self.predictive_o1_abandoned_generation =
                    self.predictive_o1_abandoned_generation.saturating_add(1);
            }
            PredictiveReadyTerminal::OvertakenReady => {
                self.predictive_ready_overtaken_ready =
                    self.predictive_ready_overtaken_ready.saturating_add(1);
                self.predictive_o1_other_safe_abandonment =
                    self.predictive_o1_other_safe_abandonment.saturating_add(1);
            }
            PredictiveReadyTerminal::OvertakenWorkerQueued => {
                self.predictive_ready_overtaken_worker_queued = self
                    .predictive_ready_overtaken_worker_queued
                    .saturating_add(1);
                self.predictive_o1_other_safe_abandonment =
                    self.predictive_o1_other_safe_abandonment.saturating_add(1);
            }
            PredictiveReadyTerminal::OtherSafeAbandonment => {
                self.predictive_ready_other_safe_abandonment = self
                    .predictive_ready_other_safe_abandonment
                    .saturating_add(1);
                self.predictive_o1_other_safe_abandonment =
                    self.predictive_o1_other_safe_abandonment.saturating_add(1);
            }
            PredictiveReadyTerminal::Failed => {
                self.predictive_ready_failed = self.predictive_ready_failed.saturating_add(1);
                self.predictive_o1_failed = self.predictive_o1_failed.saturating_add(1);
            }
            PredictiveReadyTerminal::InvalidStage => {
                self.predictive_o1_invalid_stage_terminalized = self
                    .predictive_o1_invalid_stage_terminalized
                    .saturating_add(1);
            }
        }
        self.log(
            "predictive_ready_terminal",
            vec![
                PacingField::str(
                    "identity",
                    match identity {
                        PredictiveO1LifecycleIdentity::Attempt(_) => "attempt",
                        PredictiveO1LifecycleIdentity::Physical(_) => "physical",
                    },
                ),
                PacingField::u64(
                    "predictive_attempt_id",
                    match identity {
                        PredictiveO1LifecycleIdentity::Attempt(attempt_id) => attempt_id.get(),
                        PredictiveO1LifecycleIdentity::Physical(_) => 0,
                    },
                ),
                PacingField::u64(
                    "output_frame_id",
                    match identity {
                        PredictiveO1LifecycleIdentity::Attempt(_) => 0,
                        PredictiveO1LifecycleIdentity::Physical(key) => key.frame_id,
                    },
                ),
                PacingField::str(
                    "terminal",
                    match terminal {
                        PredictiveReadyTerminal::Presented => "presented",
                        PredictiveReadyTerminal::AbandonedIdentity => "abandoned_identity",
                        PredictiveReadyTerminal::AbandonedGeneration => "abandoned_generation",
                        PredictiveReadyTerminal::OvertakenReady => "overtaken_ready",
                        PredictiveReadyTerminal::OvertakenWorkerQueued => "overtaken_worker_queued",
                        PredictiveReadyTerminal::OtherSafeAbandonment => "other_safe_abandonment",
                        PredictiveReadyTerminal::Failed => "failed",
                        PredictiveReadyTerminal::InvalidStage => "invalid_stage",
                    },
                ),
            ],
        );
        true
    }

    #[cfg(test)]
    pub(super) fn note_predictive_terminal_exact(
        &mut self,
        frame_id: Option<u64>,
        terminal: PredictiveReadyTerminal,
    ) -> bool {
        let Some(frame_id) = frame_id else {
            return false;
        };
        self.terminalize_predictive_frame(
            PredictiveO1LifecycleIdentity::Attempt(PredictiveO1AttemptId::new(frame_id)),
            terminal,
        )
    }

    pub(super) fn note_predictive_terminal_physical(
        &mut self,
        identity: Option<OutputFrameIdentitySnapshot>,
        terminal: PredictiveReadyTerminal,
    ) -> bool {
        identity.is_some_and(|identity| {
            self.terminalize_predictive_frame(
                PredictiveO1LifecycleIdentity::Physical(OutputFrameKey::from(&identity)),
                terminal,
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn note_predictive_ready_overtaken_worker_queued(&mut self, frame_id: Option<u64>) {
        if self.enabled {
            self.note_predictive_terminal_exact(
                frame_id,
                PredictiveReadyTerminal::OvertakenWorkerQueued,
            );
        }
    }

    pub(crate) fn note_predictive_ready_overtaken_worker_queued_physical(
        &mut self,
        identity: Option<OutputFrameIdentitySnapshot>,
    ) {
        if self.enabled {
            self.note_predictive_terminal_physical(
                identity,
                PredictiveReadyTerminal::OvertakenWorkerQueued,
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn note_predictive_ready_other_safe_abandonment(&mut self, frame_id: Option<u64>) {
        if self.enabled {
            self.note_predictive_terminal_exact(
                frame_id,
                PredictiveReadyTerminal::OtherSafeAbandonment,
            );
        }
    }

    pub(crate) fn note_predictive_ready_other_safe_abandonment_physical(
        &mut self,
        identity: Option<OutputFrameIdentitySnapshot>,
    ) {
        if self.enabled {
            self.note_predictive_terminal_physical(
                identity,
                PredictiveReadyTerminal::OtherSafeAbandonment,
            );
        }
    }

    pub(crate) fn note_predictive_o1_failed(&mut self) {
        if !self.enabled {
            return;
        }
        if let Some(identity) =
            lifecycle_identity(self.active_predictive_attempt, self.active_physical_key)
        {
            self.terminalize_predictive_frame(identity, PredictiveReadyTerminal::Failed);
        }
    }

    pub(crate) fn note_predictive_o1_other_safe_abandonment(&mut self) {
        if !self.enabled {
            return;
        }
        if let Some(identity) =
            lifecycle_identity(self.active_predictive_attempt, self.active_physical_key)
        {
            self.terminalize_predictive_frame(
                identity,
                PredictiveReadyTerminal::OtherSafeAbandonment,
            );
        }
    }

    pub(crate) fn note_predictive_o1_current_at_shutdown(&mut self) {
        if !self.enabled {
            return;
        }
        let remaining = self.predictive_o1_lifecycle.drain();
        self.predictive_o1_current_at_shutdown = self
            .predictive_o1_current_at_shutdown
            .saturating_add(remaining);
        self.predictive_ready_current_at_shutdown = self
            .predictive_ready_current_at_shutdown
            .saturating_add(remaining);
    }
}
