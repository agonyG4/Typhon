use super::*;

impl NativeFramePacing {
    #[cfg(test)]
    pub(crate) fn enable_for_test(&mut self) {
        self.enabled = true;
    }

    pub(crate) fn from_env() -> Self {
        let summary_enabled = std::env::var("TYPHON_FRAME_PACING_DEBUG")
            .ok()
            .is_some_and(|value| crate::native_output::perf::native_perf_log_value_enabled(&value));
        let trace_enabled = std::env::var("TYPHON_FRAME_PACING_TRACE")
            .ok()
            .is_some_and(|value| crate::native_output::perf::native_perf_log_value_enabled(&value));
        Self {
            enabled: true,
            summary_enabled: summary_enabled || trace_enabled,
            trace: trace_enabled.then(NativeTraceSink::new),
            ids: NativeOutputFrameIdSequence::new(1),
            predictive_o1_attempt_ids: PredictiveO1AttemptIdSequence::new(1),
            worker_reservation_ids: WorkerPacingReservationIdSequence::new(1),
            active: None,
            active_predictive_attempt: None,
            active_physical_identity: None,
            active_physical_key: None,
            active_origin: PreparedFrameOrigin::Normal,
            render_worker_owner: None,
            active_queued_ns: None,
            active_queued_frame_id: None,
            pending: None,
            pending_predictive_attempt: None,
            pending_physical_identity: None,
            pending_physical_key: None,
            pending_token: None,
            ready: None,
            ready_predictive_attempt: None,
            ready_physical_identity: None,
            ready_physical_key: None,
            ready_waiting_frame_id: None,
            worker_reservation: None,
            active_worker_reservation_id: None,
            ready_worker_reservation_id: None,
            render_ahead_attempts: 0,
            render_ahead_successes: 0,
            wait_for_buffer_count: 0,
            ready_submit_count: 0,
            reactive_double_frames: 0,
            reactive_double_immediate_submits: 0,
            reactive_double_actual_misses: 0,
            advisory_dispatch_slips: 0,
            predictive_triple_frames: 0,
            predictive_render_ahead_attempts: 0,
            predictive_render_ahead_ready: 0,
            predictive_ready_submits: 0,
            predictive_ready_created: 0,
            predictive_ready_submitted: 0,
            predictive_o1_created: 0,
            predictive_o1_render_ready: 0,
            predictive_o1_ready_unbound: 0,
            predictive_o1_bound: 0,
            predictive_o1_worker_queued: 0,
            predictive_o1_submitted: 0,
            predictive_o1_presented: 0,
            predictive_o1_invalid_stage_transitions: 0,
            predictive_o1_stale_stage_events: 0,
            predictive_o1_abandoned_identity: 0,
            predictive_o1_abandoned_generation: 0,
            predictive_o1_other_safe_abandonment: 0,
            predictive_o1_failed: 0,
            predictive_o1_invalid_stage_terminalized: 0,
            predictive_o1_current_at_shutdown: 0,
            predictive_unbound_created: 0,
            predictive_unbound_ready: 0,
            predictive_bound_after_predecessor_pageflip: 0,
            predictive_bound_after_render_completion: 0,
            predictive_binding_advanced_intervals: 0,
            predictive_unbound_abandoned_identity: 0,
            predictive_unbound_abandoned_generation: 0,
            predictive_ready_overtaken_ready: 0,
            predictive_ready_overtaken_worker_queued: 0,
            predictive_ready_other_safe_abandonment: 0,
            predictive_ready_failed: 0,
            predictive_ready_current_at_shutdown: 0,
            normal_ready_wait_count: 0,
            ready_pull_in_attempts: 0,
            ready_pull_in_successes: 0,
            ready_pull_in_rejected_too_late: 0,
            ready_pull_in_rejected_owned: 0,
            ready_pull_in_rejected_identity: 0,
            ready_pull_in_advanced_intervals: 0,
            scheduled_normal_target_count: 0,
            expired_deadline_wait_count: 0,
            repeated_immediate_timer_wake_count: 0,
            multiple_deadline_owner_violation_count: 0,
            adaptive_triple_entries_predicted: 0,
            adaptive_triple_entries_proven_render_miss: 0,
            adaptive_triple_entries_proven_submit_miss: 0,
            adaptive_triple_entries_proven_presentation_miss: 0,
            adaptive_triple_exits: 0,
            o1_credit2_useful_hits: 0,
            o1_credit2_unnecessary_hits: 0,
            o1_credit2_ineffective_misses: 0,
            o1_credit2_granted_not_consumed: 0,
            o1_credit2_drain_events: 0,
            o1_credit2_refill_suppressed_while_draining: 0,
            o1_credit2_pending_grant: false,
            sync_file_info_exact: 0,
            sync_file_info_approximate: 0,
            pipeline_waits: [0; 10],
            wake_lateness: BoundedSamples::default(),
            slot_hold: BoundedSamples::default(),
            ready_age: BoundedSamples::default(),
            target_error: BoundedSamples::default(),
            target_error_signed: BoundedSignedSamples::default(),
            target_interval_distance: BoundedSamples::default(),
            ready_waiting_for_target: BoundedSamples::default(),
            atomic_submit: BoundedSamples::default(),
            pageflip_intervals: BoundedSamples::default(),
            active_pageflip_intervals: BoundedSamples::default(),
            commit_to_present: BoundedSamples::default(),
            callback_admission_to_next_commit: BoundedSamples::default(),
            client_commit_to_render_start: BoundedSamples::default(),
            render_start_to_ready: BoundedSamples::default(),
            ready_to_submit: BoundedSamples::default(),
            submit_to_pageflip: BoundedSamples::default(),
            selected_target_distance_intervals: BoundedSamples::default(),
            actual_primary_distance_intervals: BoundedSamples::default(),
            fast_client_primary_present_intervals: BoundedSamples::default(),
            fast_client_actual_primary_distance_intervals: BoundedSamples::default(),
            reactive_target_early_by_intervals: 0,
            predictive_target_early_by_intervals: 0,
            reactive_target_late_by_intervals: 0,
            predictive_target_late_by_intervals: 0,
            fast_client_samples: 0,
            slow_client_samples: 0,
            fast_candidate_seen: 0,
            fast_candidate_qualified: 0,
            fast_candidate_rejected_missing_surface: 0,
            fast_candidate_rejected_nonexclusive_surface: 0,
            fast_candidate_rejected_missing_commit: 0,
            fast_candidate_rejected_missing_admission: 0,
            fast_candidate_rejected_callback_handoff: 0,
            fast_continuity_seeded: 0,
            fast_continuity_sampled: 0,
            fast_continuity_broken_surface_change: 0,
            fast_continuity_broken_nonmonotonic_commit: 0,
            fast_continuity_broken_missing_previous_present: 0,
            fast_client_continuous_samples: 0,
            fast_client_target_hit: 0,
            fast_client_target_limited: 0,
            fast_client_render_limited: 0,
            fast_client_submit_limited: 0,
            fast_client_kms_limited: 0,
            fast_client_misses: RefreshMissBuckets::default(),
            physical_claim_overtake_ready: 0,
            physical_claim_overtake_worker_queued: 0,
            physical_claim_overtake_recoveries: 0,
            physical_claim_overtake_recovery_failures: 0,
            physical_claim_fatal_violations: 0,
            physical_claim_floor_corrections: 0,
            content_attribution: [0; CONTENT_ATTRIBUTION_COUNT],
            last_prediction: None,
            last_primary_sequence: None,
            misses: RefreshMissBuckets::default(),
            last_pageflip_ns: None,
            last_fast_client_surface_id: None,
            last_fast_client_commit_ns: None,
            last_fast_client_presented_ns: None,
            idle_intervals_excluded: 0,
            early_presentation_count: 0,
            late_presentation_count: 0,
            ready_waiting_for_target_count: 0,
            ready_waiting_started_ns: None,
            last_immediate_timer_deadline: None,
            predictive_o1_lifecycle: PredictiveO1LifecycleLedger::default(),
        }
    }

    pub(crate) const fn summary_enabled(&self) -> bool {
        self.summary_enabled
    }

    pub(crate) const fn trace_enabled(&self) -> bool {
        self.trace.is_some()
    }

    pub(crate) fn note_physical_claim_overtake_ready(&mut self) {
        if self.enabled {
            self.physical_claim_overtake_ready =
                self.physical_claim_overtake_ready.saturating_add(1);
        }
    }

    pub(crate) fn note_physical_claim_overtake_worker_queued(&mut self) {
        if self.enabled {
            self.physical_claim_overtake_worker_queued =
                self.physical_claim_overtake_worker_queued.saturating_add(1);
        }
    }

    pub(crate) fn note_physical_claim_overtake_recovery(&mut self, recovered: bool) {
        if !self.enabled {
            return;
        }
        let counter = if recovered {
            &mut self.physical_claim_overtake_recoveries
        } else {
            &mut self.physical_claim_overtake_recovery_failures
        };
        *counter = counter.saturating_add(1);
    }

    pub(crate) fn note_physical_claim_fatal_violation(&mut self) {
        if self.enabled {
            self.physical_claim_fatal_violations =
                self.physical_claim_fatal_violations.saturating_add(1);
        }
    }

    pub(crate) fn note_physical_claim_floor_correction(&mut self) {
        if self.enabled {
            self.physical_claim_floor_corrections =
                self.physical_claim_floor_corrections.saturating_add(1);
        }
    }
    pub(crate) fn queue_visual(&mut self, now_ns: u64, render_generation: u64) {
        if !self.enabled {
            return;
        }
        if let Some(owner) = self.render_worker_owner {
            if self.trace.is_some() {
                self.log(
                    "visual_work_coalesced_with_render_worker_owner",
                    vec![
                        frame_id_field(Some(owner)),
                        PacingField::u64("render_generation", render_generation),
                    ],
                );
            }
            return;
        }
        if self.active.is_some() {
            // An active worker reservation may describe the predecessor
            // visual while the scheduler has already accepted newer visual
            // work.  Keep the logical ID for the supported same-ID
            // successor semantics, but detach the predecessor ticket's
            // ownership before it can be returned or cancelled.
            if self.active_worker_reservation_id.take().is_some() {
                let id = self.active;
                self.active_predictive_attempt = None;
                self.active_physical_identity = None;
                self.active_physical_key = None;
                self.active_origin = PreparedFrameOrigin::Normal;
                self.active_queued_ns = Some(now_ns);
                self.active_queued_frame_id = id;
                self.log(
                    "visual_successor_queued",
                    vec![
                        frame_id_field(id),
                        PacingField::u64("render_generation", render_generation),
                    ],
                );
            }
            return;
        }
        let id = self.ids.next();
        self.active = Some(id);
        self.active_worker_reservation_id = None;
        self.active_predictive_attempt = None;
        self.active_physical_identity = None;
        self.active_physical_key = None;
        self.active_origin = PreparedFrameOrigin::Normal;
        self.active_queued_ns = Some(now_ns);
        self.active_queued_frame_id = Some(id);
        self.log(
            "visual_queued",
            vec![
                PacingField::u64("frame_id", id.get()),
                PacingField::u64("render_generation", render_generation),
            ],
        );
    }
    /// Whether `log` records anything; callers skip building fields when not.
    pub(crate) const fn trace_active(&self) -> bool {
        self.trace.is_some()
    }

    pub(crate) fn log(&self, event: &str, fields: Vec<PacingField>) {
        if let Some(trace) = &self.trace {
            trace.send(pacing_line(event, &fields));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn log_visual_work_ownership(
        &self,
        reason: &str,
        scheduler_visual_before: bool,
        scheduler_visual_after: bool,
        pacing_active_before: Option<NativeOutputFrameId>,
        pacing_active_after: Option<NativeOutputFrameId>,
        worker_reservation_present: bool,
        active_worker_owned: bool,
        render_generation: u64,
    ) {
        self.log(
            "visual_work_ownership",
            vec![
                PacingField::str("reason", reason),
                PacingField::bool("scheduler_visual_before", scheduler_visual_before),
                PacingField::bool("scheduler_visual_after", scheduler_visual_after),
                PacingField::option_u64(
                    "pacing_active_before",
                    pacing_active_before.map(NativeOutputFrameId::get),
                ),
                PacingField::option_u64(
                    "pacing_active_after",
                    pacing_active_after.map(NativeOutputFrameId::get),
                ),
                PacingField::bool("worker_reservation_present", worker_reservation_present),
                PacingField::bool("active_worker_owned", active_worker_owned),
                PacingField::u64("render_generation", render_generation),
            ],
        );
    }

    pub(crate) const fn worker_reservation_present(&self) -> bool {
        self.worker_reservation.is_some()
    }

    pub(crate) const fn worker_reservation_ticket(&self) -> Option<WorkerPacingTicket> {
        self.worker_reservation
    }

    pub(crate) const fn active_worker_owned(&self) -> bool {
        self.active_worker_reservation_id.is_some()
    }

    pub(crate) fn note_prediction(&mut self, prediction: RenderPrediction) {
        if self.enabled {
            self.last_prediction = Some(prediction);
        }
    }
}
