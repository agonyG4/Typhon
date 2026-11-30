use super::*;

impl NativeFramePacing {
    fn classify_fast_client_candidate(
        &mut self,
        observation: ExplicitPresentationObservation,
        fast_client_threshold_ns: u64,
        callback_handoff_limited: bool,
    ) -> FastClientCandidateOutcome {
        let Some(reaction_ns) = observation.callback_reaction_ns else {
            return FastClientCandidateOutcome::NotSeen;
        };
        if reaction_ns > fast_client_threshold_ns {
            return FastClientCandidateOutcome::NotSeen;
        }
        self.fast_candidate_seen = self.fast_candidate_seen.saturating_add(1);
        let outcome = if observation.callback_surface_id.is_none() {
            FastClientCandidateOutcome::MissingSurface
        } else if !observation.callback_surface_is_exclusive {
            FastClientCandidateOutcome::NonExclusiveSurface
        } else if observation.client_commit_ns.is_none() {
            FastClientCandidateOutcome::MissingCommit
        } else if observation.callback_admission_ns.is_none() {
            FastClientCandidateOutcome::MissingAdmission
        } else if callback_handoff_limited {
            FastClientCandidateOutcome::CallbackHandoff
        } else {
            FastClientCandidateOutcome::Qualified
        };
        match outcome {
            FastClientCandidateOutcome::MissingSurface => {
                self.fast_candidate_rejected_missing_surface = self
                    .fast_candidate_rejected_missing_surface
                    .saturating_add(1);
            }
            FastClientCandidateOutcome::NonExclusiveSurface => {
                self.fast_candidate_rejected_nonexclusive_surface = self
                    .fast_candidate_rejected_nonexclusive_surface
                    .saturating_add(1);
            }
            FastClientCandidateOutcome::MissingCommit => {
                self.fast_candidate_rejected_missing_commit = self
                    .fast_candidate_rejected_missing_commit
                    .saturating_add(1);
            }
            FastClientCandidateOutcome::MissingAdmission => {
                self.fast_candidate_rejected_missing_admission = self
                    .fast_candidate_rejected_missing_admission
                    .saturating_add(1);
            }
            FastClientCandidateOutcome::CallbackHandoff => {
                self.fast_candidate_rejected_callback_handoff = self
                    .fast_candidate_rejected_callback_handoff
                    .saturating_add(1);
            }
            FastClientCandidateOutcome::Qualified => {
                self.fast_candidate_qualified = self.fast_candidate_qualified.saturating_add(1);
            }
            FastClientCandidateOutcome::NotSeen => {}
        }
        outcome
    }

    fn note_fast_client_continuity(
        &mut self,
        observation: ExplicitPresentationObservation,
        candidate: FastClientCandidateOutcome,
    ) {
        if candidate != FastClientCandidateOutcome::Qualified {
            return;
        }
        let previous_surface = self.last_fast_client_surface_id;
        let previous_commit = self.last_fast_client_commit_ns;
        let previous_present = self.last_fast_client_presented_ns;
        if previous_present.is_none() {
            if previous_surface.is_none() && previous_commit.is_none() {
                self.fast_continuity_seeded = self.fast_continuity_seeded.saturating_add(1);
            } else {
                self.fast_continuity_broken_missing_previous_present = self
                    .fast_continuity_broken_missing_previous_present
                    .saturating_add(1);
            }
        } else if observation.callback_surface_id != previous_surface {
            self.fast_continuity_broken_surface_change =
                self.fast_continuity_broken_surface_change.saturating_add(1);
        } else if observation
            .client_commit_ns
            .zip(previous_commit)
            .is_none_or(|(current, previous)| current <= previous)
        {
            self.fast_continuity_broken_nonmonotonic_commit = self
                .fast_continuity_broken_nonmonotonic_commit
                .saturating_add(1);
        } else {
            self.fast_continuity_sampled = self.fast_continuity_sampled.saturating_add(1);
        }
    }

    /// Direct primaries have no compositor render fence or render-ready
    /// service time. Adaptive/async flips also have no periodic target miss.
    pub(crate) fn note_direct_present(
        &mut self,
        mode: oblivion_one::compositor::OutputPresentationMode,
        observation: ExplicitPresentationObservation,
    ) {
        if mode == oblivion_one::compositor::OutputPresentationMode::Vsync {
            self.note_explicit_present(observation);
            return;
        }
        self.note_nonfixed_direct_present(
            observation.presented_ns,
            observation.submit_started_ns,
            observation.submit_returned_ns,
        );
    }

    pub(crate) fn note_nonfixed_direct_present(
        &mut self,
        presented_ns: u64,
        submit_started_ns: u64,
        submit_returned_ns: u64,
    ) {
        if !self.enabled {
            return;
        }
        // Don't join a later fixed observation to an adaptive/async sample.
        self.last_primary_sequence = None;
        self.last_fast_client_surface_id = None;
        self.last_fast_client_commit_ns = None;
        self.last_fast_client_presented_ns = None;
        self.submit_to_pageflip
            .record(presented_ns.saturating_sub(submit_returned_ns) / 1_000);
        self.atomic_submit
            .record(submit_returned_ns.saturating_sub(submit_started_ns) / 1_000);
    }

    pub(crate) fn note_explicit_present(&mut self, observation: ExplicitPresentationObservation) {
        if !self.enabled {
            return;
        }
        let refresh_interval_ns = observation.refresh_interval_ns.max(1);
        let previous_primary_sequence = observation
            .previous_primary_sequence
            .or(self.last_primary_sequence);
        let selected_target_distance = previous_primary_sequence
            .map(|previous| observation.planned_sequence.saturating_sub(previous))
            .unwrap_or_default();
        let actual_primary_distance = previous_primary_sequence
            .map(|previous| observation.actual_sequence.saturating_sub(previous))
            .unwrap_or_default();
        if previous_primary_sequence.is_some() {
            self.selected_target_distance_intervals
                .record(selected_target_distance);
            self.actual_primary_distance_intervals
                .record(actual_primary_distance);
        }
        self.last_primary_sequence = Some(observation.actual_sequence);
        if let Some(client_commit_ns) = observation.client_commit_ns
            && observation.composite_started_ns >= client_commit_ns
        {
            self.client_commit_to_render_start.record(
                observation
                    .composite_started_ns
                    .saturating_sub(client_commit_ns)
                    / 1_000,
            );
        }
        self.render_start_to_ready.record(
            observation
                .rendered_ns
                .saturating_sub(observation.composite_started_ns)
                / 1_000,
        );
        self.ready_to_submit.record(
            observation
                .submit_started_ns
                .saturating_sub(observation.rendered_ns)
                / 1_000,
        );
        self.submit_to_pageflip.record(
            observation
                .presented_ns
                .saturating_sub(observation.submit_returned_ns)
                / 1_000,
        );
        let target_distance = observation
            .target_ns
            .abs_diff(observation.presented_ns)
            .div_ceil(refresh_interval_ns);
        let target_is_early = observation.target_ns <= observation.presented_ns;
        match (observation.target_reason, target_is_early) {
            (PresentationTargetReason::ReactiveDouble, true) => {
                self.reactive_target_early_by_intervals = self
                    .reactive_target_early_by_intervals
                    .saturating_add(target_distance);
            }
            (PresentationTargetReason::ReactiveDouble, false) => {
                self.reactive_target_late_by_intervals = self
                    .reactive_target_late_by_intervals
                    .saturating_add(target_distance);
            }
            (_, true) => {
                self.predictive_target_early_by_intervals = self
                    .predictive_target_early_by_intervals
                    .saturating_add(target_distance);
            }
            (_, false) => {
                self.predictive_target_late_by_intervals = self
                    .predictive_target_late_by_intervals
                    .saturating_add(target_distance);
            }
        }
        let earliest_feasible_distance = previous_primary_sequence
            .map(|previous| {
                observation
                    .target_selection
                    .earliest_feasible_sequence
                    .saturating_sub(previous)
            })
            .unwrap_or(selected_target_distance);
        let fast_client_threshold_ns = (refresh_interval_ns / 2).min(2_000_000);
        if let Some(reaction_ns) = observation.callback_reaction_ns {
            self.callback_admission_to_next_commit
                .record(reaction_ns / 1_000);
            if reaction_ns <= fast_client_threshold_ns {
                self.fast_client_samples = self.fast_client_samples.saturating_add(1);
            } else {
                self.slow_client_samples = self.slow_client_samples.saturating_add(1);
            }
        }
        let callback_handoff_limited = observation
            .callback_admission_ns
            .zip(observation.client_commit_ns)
            .zip(self.last_pageflip_ns)
            .is_some_and(|((admission_ns, commit_ns), previous_pageflip_ns)| {
                admission_ns >= previous_pageflip_ns.saturating_add(refresh_interval_ns)
                    && commit_ns > previous_pageflip_ns.saturating_add(refresh_interval_ns)
                    && observation
                        .callback_reaction_ns
                        .is_some_and(|reaction| reaction <= fast_client_threshold_ns)
            });
        let attribution = classify_content_frame(
            callback_handoff_limited,
            observation.callback_reaction_ns,
            fast_client_threshold_ns,
            selected_target_distance,
            actual_primary_distance,
            observation.target_selection,
            earliest_feasible_distance,
            observation.render_missed,
            observation.submit_missed,
            observation.kms_slipped,
        );
        let fast_client_candidate = self.classify_fast_client_candidate(
            observation,
            fast_client_threshold_ns,
            callback_handoff_limited,
        );
        self.note_fast_client_continuity(observation, fast_client_candidate);
        let fast_interval_us = self
            .last_fast_client_presented_ns
            .map(|previous| observation.presented_ns.saturating_sub(previous) / 1_000);
        let continuous_fast_client = fast_client_candidate == FastClientCandidateOutcome::Qualified
            && observation
                .callback_surface_id
                .is_some_and(|surface_id| self.last_fast_client_surface_id == Some(surface_id))
            && observation
                .client_commit_ns
                .zip(self.last_fast_client_commit_ns)
                .is_some_and(|(current, previous)| current > previous)
            // The exact callback admission and next visual commit prove that
            // useful demand remained outstanding. A long physical interval
            // is therefore a compositor tail, not evidence of idle time.
            && fast_interval_us.is_some();
        if continuous_fast_client {
            self.fast_client_continuous_samples =
                self.fast_client_continuous_samples.saturating_add(1);
            if let Some(interval_us) = fast_interval_us {
                self.fast_client_primary_present_intervals
                    .record(interval_us);
                self.fast_client_misses
                    .record(interval_us, refresh_interval_ns / 1_000);
            }
            self.fast_client_actual_primary_distance_intervals
                .record(actual_primary_distance);
            match attribution {
                ContentCadenceAttribution::TargetHit => {
                    self.fast_client_target_hit = self.fast_client_target_hit.saturating_add(1);
                }
                ContentCadenceAttribution::TargetLimited => {
                    self.fast_client_target_limited =
                        self.fast_client_target_limited.saturating_add(1);
                }
                ContentCadenceAttribution::RenderLimited => {
                    self.fast_client_render_limited =
                        self.fast_client_render_limited.saturating_add(1);
                }
                ContentCadenceAttribution::SubmitLimited => {
                    self.fast_client_submit_limited =
                        self.fast_client_submit_limited.saturating_add(1);
                }
                ContentCadenceAttribution::KmsLimited => {
                    self.fast_client_kms_limited = self.fast_client_kms_limited.saturating_add(1);
                }
                ContentCadenceAttribution::CallbackHandoffLimited
                | ContentCadenceAttribution::ClientLimited => {}
            }
        }
        if fast_client_candidate == FastClientCandidateOutcome::Qualified {
            self.last_fast_client_surface_id = observation.callback_surface_id;
            self.last_fast_client_commit_ns = observation.client_commit_ns;
            self.last_fast_client_presented_ns = Some(observation.presented_ns);
        } else {
            self.last_fast_client_surface_id = None;
            self.last_fast_client_commit_ns = None;
            self.last_fast_client_presented_ns = None;
        }
        let attribution_index = attribution.index();
        self.content_attribution[attribution_index] =
            self.content_attribution[attribution_index].saturating_add(1);
        let signed_error_ns = if observation.presented_ns >= observation.target_ns {
            i64::try_from(
                observation
                    .presented_ns
                    .saturating_sub(observation.target_ns),
            )
            .unwrap_or(i64::MAX)
        } else {
            -i64::try_from(
                observation
                    .target_ns
                    .saturating_sub(observation.presented_ns),
            )
            .unwrap_or(i64::MAX)
        };
        self.target_error
            .record(signed_error_ns.unsigned_abs() / 1_000);
        self.target_error_signed.record(signed_error_ns / 1_000);
        self.target_interval_distance.record(
            observation
                .planned_sequence
                .abs_diff(observation.actual_sequence),
        );
        if observation.reactive_double && observation.actual_sequence > observation.planned_sequence
        {
            self.reactive_double_actual_misses = self
                .reactive_double_actual_misses
                .saturating_add(observation.actual_sequence - observation.planned_sequence);
        }
        if signed_error_ns < -(TARGET_TIMESTAMP_TOLERANCE_NS as i64) {
            self.early_presentation_count += 1;
        } else if signed_error_ns > TARGET_TIMESTAMP_TOLERANCE_NS as i64 {
            self.late_presentation_count += 1;
        }
        self.slot_hold.record(
            observation
                .submit_returned_ns
                .saturating_sub(observation.composite_started_ns)
                / 1_000,
        );
        self.ready_age.record(
            observation
                .submit_started_ns
                .saturating_sub(observation.rendered_ns)
                / 1_000,
        );
        self.atomic_submit.record(
            observation
                .submit_returned_ns
                .saturating_sub(observation.submit_started_ns)
                / 1_000,
        );
    }
}
