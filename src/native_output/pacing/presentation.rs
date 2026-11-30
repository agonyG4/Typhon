use super::*;

impl NativeFramePacing {
    #[cfg(test)]
    pub(crate) fn note_pageflip(
        &mut self,
        now_ns: u64,
        submitted_at_ns: u64,
        token: u64,
        refresh_interval_us: u64,
    ) {
        self.note_pageflip_exact(None, now_ns, submitted_at_ns, token, refresh_interval_us);
    }

    pub(crate) fn note_pageflip_exact(
        &mut self,
        physical_identity: Option<OutputFrameIdentitySnapshot>,
        now_ns: u64,
        submitted_at_ns: u64,
        token: u64,
        refresh_interval_us: u64,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(last) = self.last_pageflip_ns {
            let us = now_ns.saturating_sub(last) / 1_000;
            self.pageflip_intervals.record(us);
            if is_active_refresh_interval(us, refresh_interval_us) {
                self.active_pageflip_intervals.record(us);
                self.misses.record(us, refresh_interval_us);
            } else {
                self.idle_intervals_excluded = self.idle_intervals_excluded.saturating_add(1);
            }
        }
        self.last_pageflip_ns = Some(now_ns);
        let commit_us = now_ns.saturating_sub(submitted_at_ns) / 1_000;
        self.commit_to_present.record(commit_us);
        let id = self.pending.take();
        self.pending_physical_identity.take();
        let pending_physical_key = self.pending_physical_key.take();
        let pending_predictive_attempt = self.pending_predictive_attempt.take();
        self.pending_token = None;
        let predictive_attempt_id = pending_predictive_attempt.map(|attempt| attempt.get());
        if let Some(attempt_id) = pending_predictive_attempt {
            let actual_key = physical_identity.as_ref().map(OutputFrameKey::from);
            let identity = match (pending_physical_key, actual_key) {
                (Some(expected), Some(actual)) if expected == actual => {
                    Some(PredictiveO1LifecycleIdentity::Physical(actual))
                }
                (Some(expected), Some(actual)) => {
                    self.predictive_o1_invalid_stage_transitions = self
                        .predictive_o1_invalid_stage_transitions
                        .saturating_add(1);
                    self.terminalize_predictive_frame(
                        PredictiveO1LifecycleIdentity::Physical(expected),
                        PredictiveReadyTerminal::InvalidStage,
                    );
                    self.log(
                        "predictive_physical_identity_mismatch",
                        vec![
                            PacingField::u64("predictive_attempt_id", attempt_id.get()),
                            PacingField::u64("expected_output_frame_id", expected.frame_id),
                            PacingField::u64("actual_output_frame_id", actual.frame_id),
                        ],
                    );
                    None
                }
                (Some(expected), None) => {
                    self.predictive_o1_invalid_stage_transitions = self
                        .predictive_o1_invalid_stage_transitions
                        .saturating_add(1);
                    self.terminalize_predictive_frame(
                        PredictiveO1LifecycleIdentity::Physical(expected),
                        PredictiveReadyTerminal::InvalidStage,
                    );
                    self.log(
                        "predictive_physical_identity_missing",
                        vec![
                            PacingField::u64("predictive_attempt_id", attempt_id.get()),
                            PacingField::u64("expected_output_frame_id", expected.frame_id),
                        ],
                    );
                    None
                }
                (None, Some(actual)) => {
                    self.predictive_o1_invalid_stage_transitions = self
                        .predictive_o1_invalid_stage_transitions
                        .saturating_add(1);
                    self.terminalize_predictive_frame(
                        PredictiveO1LifecycleIdentity::Attempt(attempt_id),
                        PredictiveReadyTerminal::InvalidStage,
                    );
                    self.log(
                        "predictive_physical_identity_unbound",
                        vec![
                            PacingField::u64("predictive_attempt_id", attempt_id.get()),
                            PacingField::u64("actual_output_frame_id", actual.frame_id),
                        ],
                    );
                    None
                }
                (None, None) => Some(PredictiveO1LifecycleIdentity::Attempt(attempt_id)),
            };
            if let Some(identity) = identity
                && self.note_predictive_stage(identity, PredictiveO1Stage::Presented)
            {
                self.terminalize_predictive_frame(identity, PredictiveReadyTerminal::Presented);
            }
        }
        self.log(
            "pageflip_complete",
            vec![
                frame_id_field(id),
                PacingField::option_u64("predictive_attempt_id", predictive_attempt_id),
                PacingField::option_u64(
                    "output_frame_id",
                    physical_identity.map(|identity| identity.frame_id),
                ),
                PacingField::u64("pageflip_token", token),
                PacingField::u64("pageflip_complete_ns", now_ns),
                PacingField::u64("commit_to_present_us", commit_us),
            ],
        );
    }
    pub(crate) fn last_pageflip_ns(&self) -> Option<u64> {
        self.last_pageflip_ns
    }
    pub(crate) fn note_wake_lateness(&mut self, lateness_ns: u64) {
        if self.enabled {
            self.wake_lateness.record(lateness_ns / 1_000);
        }
    }
    pub(crate) fn note_deadline_state(
        &mut self,
        decision: SchedulerDecision,
        now_ns: u64,
        scheduler_deadline: Option<u64>,
        visual_deadline: Option<u64>,
        ready_frame_present: bool,
        timer_wake: bool,
    ) {
        if !self.enabled {
            return;
        }
        if visual_deadline.is_some() && ready_frame_present {
            self.multiple_deadline_owner_violation_count += 1;
        }
        let deadline = match (scheduler_deadline, visual_deadline) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (Some(deadline), None) | (None, Some(deadline)) => Some(deadline),
            (None, None) => None,
        };
        if decision == SchedulerDecision::WaitForRefresh
            && deadline.is_some_and(|deadline| deadline <= now_ns)
        {
            self.expired_deadline_wait_count += 1;
        }
        if timer_wake && deadline.is_some_and(|deadline| deadline <= now_ns) {
            if self.last_immediate_timer_deadline == deadline {
                self.repeated_immediate_timer_wake_count += 1;
            }
            self.last_immediate_timer_deadline = deadline;
        } else {
            self.last_immediate_timer_deadline = None;
        }
    }
}
