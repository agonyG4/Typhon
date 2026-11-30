use super::*;

impl NativeFramePacing {
    pub(crate) fn note_adaptive_transition(
        &mut self,
        before: AdaptiveBufferingMode,
        after: AdaptiveBufferingMode,
        miss: Option<ProvenDeadlineMiss>,
    ) {
        if !self.enabled || before == after {
            return;
        }
        match (before, after, miss) {
            (AdaptiveBufferingMode::Double, AdaptiveBufferingMode::Triple, None) => {
                self.adaptive_triple_entries_predicted += 1;
            }
            (
                AdaptiveBufferingMode::Double,
                AdaptiveBufferingMode::Triple,
                Some(ProvenDeadlineMiss::KmsDispatch),
            ) => self.adaptive_triple_entries_proven_submit_miss += 1,
            (
                AdaptiveBufferingMode::Double,
                AdaptiveBufferingMode::Triple,
                Some(ProvenDeadlineMiss::KmsApplyGuard),
            ) => self.adaptive_triple_entries_proven_presentation_miss += 1,
            (AdaptiveBufferingMode::Double, AdaptiveBufferingMode::Triple, Some(_)) => {
                self.adaptive_triple_entries_proven_render_miss += 1;
            }
            (AdaptiveBufferingMode::Triple, AdaptiveBufferingMode::Double, _) => {
                self.adaptive_triple_exits += 1;
            }
            _ => {}
        }
    }
    pub(crate) fn note_pipeline_wait(&mut self, reason: PipelineWaitReason) {
        if !self.enabled {
            return;
        }
        let index = match reason {
            PipelineWaitReason::RefreshDeadline => 0,
            PipelineWaitReason::NoFreeSlot => 1,
            PipelineWaitReason::PreparedFrameExists => 2,
            PipelineWaitReason::FuturePrimaryDepthFull => 3,
            PipelineWaitReason::WorkerQueueOccupied => 4,
            PipelineWaitReason::KernelCommitPending => 5,
            PipelineWaitReason::RenderFence => 6,
            PipelineWaitReason::DirectSteadyState => 7,
            PipelineWaitReason::CompatibilityPath => 8,
            PipelineWaitReason::TripleCapabilityUnavailable => 9,
        };
        self.pipeline_waits[index] = self.pipeline_waits[index].saturating_add(1);
    }

    pub(crate) const fn buffering_metrics(&self) -> NativeBufferingMetrics {
        NativeBufferingMetrics {
            reactive_double_frames: self.reactive_double_frames,
            predictive_triple_frames: self.predictive_triple_frames,
            render_ahead_attempts: self.render_ahead_attempts,
            render_ahead_ready: self.predictive_render_ahead_ready,
            ready_submits: self.ready_submit_count,
            triple_entries_predicted: self.adaptive_triple_entries_predicted,
            triple_entries_render_miss: self.adaptive_triple_entries_proven_render_miss,
            triple_entries_submit_miss: self.adaptive_triple_entries_proven_submit_miss,
            triple_entries_presentation_miss: self.adaptive_triple_entries_proven_presentation_miss,
            triple_exits: self.adaptive_triple_exits,
            o1_credit2_useful_hits: self.o1_credit2_useful_hits,
            o1_credit2_unnecessary_hits: self.o1_credit2_unnecessary_hits,
            o1_credit2_ineffective_misses: self.o1_credit2_ineffective_misses,
            o1_credit2_granted_not_consumed: self.o1_credit2_granted_not_consumed,
            o1_credit2_drain_events: self.o1_credit2_drain_events,
            o1_credit2_refill_suppressed_while_draining: self
                .o1_credit2_refill_suppressed_while_draining,
            ready_pull_in_attempts: self.ready_pull_in_attempts,
            ready_pull_in_successes: self.ready_pull_in_successes,
            ready_pull_in_rejected_too_late: self.ready_pull_in_rejected_too_late,
            ready_pull_in_rejected_owned: self.ready_pull_in_rejected_owned,
            ready_pull_in_rejected_identity: self.ready_pull_in_rejected_identity,
            ready_pull_in_advanced_intervals: self.ready_pull_in_advanced_intervals,
        }
    }

    pub(crate) fn timing_metrics(&self) -> NativePacingTimingMetrics {
        NativePacingTimingMetrics {
            wake_lateness: self.wake_lateness.percentiles(),
            target_error: self.target_error.percentiles(),
            pageflip_interval: self.pageflip_intervals.percentiles(),
            active_pageflip_interval: self.active_pageflip_intervals.percentiles(),
            commit_to_present: self.commit_to_present.percentiles(),
            missed_refresh_1x: self.misses.missed_1x,
            missed_refresh_2x: self.misses.missed_2x,
            missed_refresh_3x_or_more: self.misses.missed_3x_or_more,
        }
    }

    pub(crate) fn content_summary_line(&self) -> String {
        let (primary50, primary95, primary99) = self.active_pageflip_intervals.percentiles();
        let (callback50, callback95, callback99) =
            self.callback_admission_to_next_commit.percentiles();
        let (client50, client95, client99) = self.client_commit_to_render_start.percentiles();
        let (render50, render95, render99) = self.render_start_to_ready.percentiles();
        let (ready50, ready95, ready99) = self.ready_to_submit.percentiles();
        let (submit50, submit95, submit99) = self.submit_to_pageflip.percentiles();
        let (selected50, selected95, selected99) =
            self.selected_target_distance_intervals.percentiles();
        let (actual50, actual95, actual99) = self.actual_primary_distance_intervals.percentiles();
        let (fast_primary50, fast_primary95, fast_primary99) =
            self.fast_client_primary_present_intervals.percentiles();
        let (fast_actual50, fast_actual95, fast_actual99) = self
            .fast_client_actual_primary_distance_intervals
            .percentiles();
        let prediction = self.last_prediction;
        pacing_line(
            "native_content_frame_clock_summary",
            &[
                PacingField::u64("primary_present_interval_p50_us", primary50),
                PacingField::u64("primary_present_interval_p95_us", primary95),
                PacingField::u64("primary_present_interval_p99_us", primary99),
                PacingField::u64("callback_admission_to_next_commit_p50_us", callback50),
                PacingField::u64("callback_admission_to_next_commit_p95_us", callback95),
                PacingField::u64("callback_admission_to_next_commit_p99_us", callback99),
                PacingField::u64("client_commit_to_render_start_p50_us", client50),
                PacingField::u64("client_commit_to_render_start_p95_us", client95),
                PacingField::u64("client_commit_to_render_start_p99_us", client99),
                PacingField::u64("render_start_to_ready_p50_us", render50),
                PacingField::u64("render_start_to_ready_p95_us", render95),
                PacingField::u64("render_start_to_ready_p99_us", render99),
                PacingField::u64("ready_to_submit_p50_us", ready50),
                PacingField::u64("ready_to_submit_p95_us", ready95),
                PacingField::u64("ready_to_submit_p99_us", ready99),
                PacingField::u64("submit_to_pageflip_p50_us", submit50),
                PacingField::u64("submit_to_pageflip_p95_us", submit95),
                PacingField::u64("submit_to_pageflip_p99_us", submit99),
                PacingField::u64("selected_target_distance_intervals_p50", selected50),
                PacingField::u64("selected_target_distance_intervals_p95", selected95),
                PacingField::u64("selected_target_distance_intervals_p99", selected99),
                PacingField::u64("actual_primary_distance_intervals_p50", actual50),
                PacingField::u64("actual_primary_distance_intervals_p95", actual95),
                PacingField::u64("actual_primary_distance_intervals_p99", actual99),
                PacingField::u64(
                    "reactive_target_early_by_intervals",
                    self.reactive_target_early_by_intervals,
                ),
                PacingField::u64(
                    "predictive_target_early_by_intervals",
                    self.predictive_target_early_by_intervals,
                ),
                PacingField::u64(
                    "reactive_target_late_by_intervals",
                    self.reactive_target_late_by_intervals,
                ),
                PacingField::u64(
                    "predictive_target_late_by_intervals",
                    self.predictive_target_late_by_intervals,
                ),
                PacingField::u64("fast_client_samples", self.fast_client_samples),
                PacingField::u64("slow_client_samples", self.slow_client_samples),
                PacingField::u64("fast_candidate_seen", self.fast_candidate_seen),
                PacingField::u64("fast_candidate_qualified", self.fast_candidate_qualified),
                PacingField::u64(
                    "fast_candidate_rejected_missing_surface",
                    self.fast_candidate_rejected_missing_surface,
                ),
                PacingField::u64(
                    "fast_candidate_rejected_nonexclusive_surface",
                    self.fast_candidate_rejected_nonexclusive_surface,
                ),
                PacingField::u64(
                    "fast_candidate_rejected_missing_commit",
                    self.fast_candidate_rejected_missing_commit,
                ),
                PacingField::u64(
                    "fast_candidate_rejected_missing_admission",
                    self.fast_candidate_rejected_missing_admission,
                ),
                PacingField::u64(
                    "fast_candidate_rejected_callback_handoff",
                    self.fast_candidate_rejected_callback_handoff,
                ),
                PacingField::u64("fast_continuity_seeded", self.fast_continuity_seeded),
                PacingField::u64("fast_continuity_sampled", self.fast_continuity_sampled),
                PacingField::u64(
                    "fast_continuity_broken_surface_change",
                    self.fast_continuity_broken_surface_change,
                ),
                PacingField::u64(
                    "fast_continuity_broken_nonmonotonic_commit",
                    self.fast_continuity_broken_nonmonotonic_commit,
                ),
                PacingField::u64(
                    "fast_continuity_broken_missing_previous_present",
                    self.fast_continuity_broken_missing_previous_present,
                ),
                PacingField::u64(
                    "fast_client_continuous_samples",
                    self.fast_client_continuous_samples,
                ),
                PacingField::u64(
                    "fast_client_primary_present_interval_p50_us",
                    fast_primary50,
                ),
                PacingField::u64(
                    "fast_client_primary_present_interval_p95_us",
                    fast_primary95,
                ),
                PacingField::u64(
                    "fast_client_primary_present_interval_p99_us",
                    fast_primary99,
                ),
                PacingField::u64("fast_client_actual_primary_distance_p50", fast_actual50),
                PacingField::u64("fast_client_actual_primary_distance_p95", fast_actual95),
                PacingField::u64("fast_client_actual_primary_distance_p99", fast_actual99),
                PacingField::u64(
                    "fast_client_missed_refresh_1x",
                    self.fast_client_misses.missed_1x,
                ),
                PacingField::u64(
                    "fast_client_missed_refresh_2x",
                    self.fast_client_misses.missed_2x,
                ),
                PacingField::u64(
                    "fast_client_missed_refresh_3x_or_more",
                    self.fast_client_misses.missed_3x_or_more,
                ),
                PacingField::u64("fast_client_target_hit", self.fast_client_target_hit),
                PacingField::u64(
                    "fast_client_target_limited",
                    self.fast_client_target_limited,
                ),
                PacingField::u64(
                    "fast_client_render_limited",
                    self.fast_client_render_limited,
                ),
                PacingField::u64(
                    "fast_client_submit_limited",
                    self.fast_client_submit_limited,
                ),
                PacingField::u64("fast_client_kms_limited", self.fast_client_kms_limited),
                PacingField::u64(
                    "physical_claim_overtake_ready",
                    self.physical_claim_overtake_ready,
                ),
                PacingField::u64(
                    "physical_claim_overtake_worker_queued",
                    self.physical_claim_overtake_worker_queued,
                ),
                PacingField::u64(
                    "physical_claim_overtake_recoveries",
                    self.physical_claim_overtake_recoveries,
                ),
                PacingField::u64(
                    "physical_claim_overtake_recovery_failures",
                    self.physical_claim_overtake_recovery_failures,
                ),
                PacingField::u64(
                    "physical_claim_fatal_violations",
                    self.physical_claim_fatal_violations,
                ),
                PacingField::u64(
                    "physical_claim_floor_corrections",
                    self.physical_claim_floor_corrections,
                ),
                PacingField::u64(
                    "content_attribution_callback_handoff_limited",
                    self.content_attribution
                        [ContentCadenceAttribution::CallbackHandoffLimited.index()],
                ),
                PacingField::u64(
                    "content_attribution_client_limited",
                    self.content_attribution[ContentCadenceAttribution::ClientLimited.index()],
                ),
                PacingField::u64(
                    "content_attribution_target_limited",
                    self.content_attribution[ContentCadenceAttribution::TargetLimited.index()],
                ),
                PacingField::u64(
                    "content_attribution_render_limited",
                    self.content_attribution[ContentCadenceAttribution::RenderLimited.index()],
                ),
                PacingField::u64(
                    "content_attribution_submit_limited",
                    self.content_attribution[ContentCadenceAttribution::SubmitLimited.index()],
                ),
                PacingField::u64(
                    "content_attribution_kms_limited",
                    self.content_attribution[ContentCadenceAttribution::KmsLimited.index()],
                ),
                PacingField::u64(
                    "content_attribution_target_hit",
                    self.content_attribution[ContentCadenceAttribution::TargetHit.index()],
                ),
                PacingField::u64(
                    "prediction_ewma_render_ns",
                    prediction.map_or(0, |value| value.ewma_render_ns),
                ),
                PacingField::u64(
                    "prediction_upper_render_deviation_ns",
                    prediction.map_or(0, |value| value.upper_render_deviation_ns),
                ),
                PacingField::u64(
                    "prediction_p90_recent_render_ns",
                    prediction.map_or(0, |value| value.p90_recent_render_ns),
                ),
                PacingField::u64(
                    "prediction_render_risk_ns",
                    prediction.map_or(0, |value| value.render_risk_ns),
                ),
                PacingField::u64(
                    "prediction_independent_total_cost_ns",
                    prediction.map_or(0, |value| value.independent_total_cost_ns),
                ),
                PacingField::u64(
                    "prediction_warm_parallel_total_cost_ns",
                    prediction.map_or(0, |value| value.warm_parallel_total_cost_ns),
                ),
                PacingField::u64(
                    "prediction_independent_p90_floor_ns",
                    prediction.map_or(0, |value| value.independent_p90_floor_ns),
                ),
                PacingField::u64(
                    "prediction_worker_non_ioctl_lead_ns",
                    prediction.map_or(0, |value| value.worker_non_ioctl_lead_ns),
                ),
                PacingField::usize(
                    "prediction_miss_recovery_remaining",
                    prediction.map_or(0, |value| value.miss_recovery_remaining),
                ),
                PacingField::u64(
                    "prediction_p95_wake_lateness_ns",
                    prediction.map_or(0, |value| value.p95_wake_lateness_ns),
                ),
                PacingField::u64(
                    "prediction_p95_worker_queue_residency_ns",
                    prediction.map_or(0, |value| value.p95_worker_queue_residency_ns),
                ),
                PacingField::u64(
                    "prediction_p95_worker_pre_submit_ns",
                    prediction.map_or(0, |value| value.p95_worker_pre_submit_ns),
                ),
                PacingField::u64(
                    "prediction_p95_worker_dispatch_ns",
                    prediction.map_or(0, |value| value.p95_worker_dispatch_ns),
                ),
                PacingField::u64(
                    "prediction_p95_atomic_ioctl_ns",
                    prediction.map_or(0, |value| value.p95_atomic_ioctl_ns),
                ),
                PacingField::u64(
                    "prediction_p95_atomic_submit_ns",
                    prediction.map_or(0, |value| value.p95_atomic_submit_ns),
                ),
                PacingField::u64(
                    "prediction_p95_target_slip_ns",
                    prediction.map_or(0, |value| value.p95_target_slip_ns),
                ),
                PacingField::u64(
                    "prediction_exact_render_ready_risk_ns",
                    prediction.map_or(0, |value| value.exact_render_ready_risk_ns),
                ),
                PacingField::u64(
                    "prediction_exact_queue_ready_risk_ns",
                    prediction.map_or(0, |value| value.exact_queue_ready_risk_ns),
                ),
                PacingField::u64(
                    "prediction_parallel_service_ns",
                    prediction.map_or(0, |value| value.parallel_service_ns),
                ),
                PacingField::u64(
                    "prediction_parallel_samples",
                    prediction.map_or(0, |value| value.parallel_samples as u64),
                ),
                PacingField::str(
                    "prediction_estimator_mode",
                    prediction.map_or("cold_start", |value| value.estimator_mode.as_str()),
                ),
                PacingField::u64(
                    "prediction_kms_dispatch_budget_ns",
                    prediction.map_or(0, |value| value.kms_dispatch_budget_ns),
                ),
                PacingField::u64(
                    "prediction_kms_apply_guard_ns",
                    prediction.map_or(0, |value| value.kms_apply_guard_ns),
                ),
                PacingField::u64(
                    "prediction_kms_total_lead_ns",
                    prediction.map_or(0, |value| value.kms_total_lead_ns),
                ),
                PacingField::u64(
                    "prediction_total_cost_ns",
                    prediction.map_or(0, |value| value.total_cost_ns),
                ),
                PacingField::bool(
                    "prediction_cold_wake_guard",
                    prediction.is_some_and(|value| value.cold_wake_guard),
                ),
            ],
        )
    }
    pub(crate) fn note_fence_timestamp_quality(&mut self, quality: FenceTimestampQuality) {
        if !self.enabled {
            return;
        }
        match quality {
            FenceTimestampQuality::ExactSyncFile => self.sync_file_info_exact += 1,
            FenceTimestampQuality::ObservedApproximate => self.sync_file_info_approximate += 1,
        }
    }

    pub(crate) fn note_advisory_dispatch_slip(&mut self) {
        if self.enabled {
            self.advisory_dispatch_slips = self.advisory_dispatch_slips.saturating_add(1);
        }
    }
    pub(crate) fn summary_line(
        &self,
        compositor_trace_dropped_entries: u64,
        target_identity_reuse_after_abandonment: u64,
    ) -> String {
        let (pf50, pf95, pf99) = self.pageflip_intervals.percentiles();
        let (active_pf50, active_pf95, active_pf99) = self.active_pageflip_intervals.percentiles();
        let (cp50, cp95, cp99) = self.commit_to_present.percentiles();
        let (wake50, wake95, wake99) = self.wake_lateness.percentiles();
        let (slot50, slot95, slot99) = self.slot_hold.percentiles();
        let (ready50, ready95, ready99) = self.ready_age.percentiles();
        let (target50, target95, target99) = self.target_error.percentiles();
        let (target_signed50, target_signed95, target_signed99) =
            self.target_error_signed.percentiles();
        let (target_distance50, target_distance95, target_distance99) =
            self.target_interval_distance.percentiles();
        let (ready_wait50, ready_wait95, ready_wait99) =
            self.ready_waiting_for_target.percentiles();
        let (submit50, submit95, submit99) = self.atomic_submit.percentiles();
        let predictive_o1_terminal_total = self
            .predictive_o1_presented
            .saturating_add(self.predictive_o1_abandoned_identity)
            .saturating_add(self.predictive_o1_abandoned_generation)
            .saturating_add(self.predictive_o1_other_safe_abandonment)
            .saturating_add(self.predictive_o1_failed)
            .saturating_add(self.predictive_o1_invalid_stage_terminalized)
            .saturating_add(self.predictive_o1_current_at_shutdown);
        let predictive_o1_remainder = self
            .predictive_o1_created
            .saturating_sub(predictive_o1_terminal_total);
        pacing_line(
            "summary",
            &[
                PacingField::u64("render_ahead_attempts", self.render_ahead_attempts),
                PacingField::u64("render_ahead_successes", self.render_ahead_successes),
                PacingField::u64("wait_for_buffer_count", self.wait_for_buffer_count),
                PacingField::u64("ready_submit_count", self.ready_submit_count),
                PacingField::u64("reactive_double_frames", self.reactive_double_frames),
                PacingField::u64(
                    "reactive_double_immediate_submits",
                    self.reactive_double_immediate_submits,
                ),
                PacingField::u64(
                    "reactive_double_actual_misses",
                    self.reactive_double_actual_misses,
                ),
                PacingField::u64("advisory_dispatch_slips", self.advisory_dispatch_slips),
                PacingField::u64(
                    "predictive_render_ahead_attempts",
                    self.predictive_render_ahead_attempts,
                ),
                PacingField::u64(
                    "predictive_render_ahead_ready",
                    self.predictive_render_ahead_ready,
                ),
                PacingField::u64("predictive_ready_submits", self.predictive_ready_submits),
                PacingField::u64("predictive_ready_created", self.predictive_ready_created),
                PacingField::u64("predictive_o1_created", self.predictive_o1_created),
                PacingField::u64(
                    "predictive_o1_render_ready",
                    self.predictive_o1_render_ready,
                ),
                PacingField::u64(
                    "predictive_o1_ready_unbound",
                    self.predictive_o1_ready_unbound,
                ),
                PacingField::u64("predictive_o1_bound", self.predictive_o1_bound),
                PacingField::u64(
                    "predictive_o1_worker_queued",
                    self.predictive_o1_worker_queued,
                ),
                PacingField::u64("predictive_o1_submitted", self.predictive_o1_submitted),
                PacingField::u64("predictive_o1_presented", self.predictive_o1_presented),
                PacingField::u64(
                    "predictive_o1_invalid_stage_transitions",
                    self.predictive_o1_invalid_stage_transitions,
                ),
                PacingField::u64(
                    "predictive_o1_stale_stage_events",
                    self.predictive_o1_stale_stage_events,
                ),
                PacingField::u64(
                    "predictive_o1_abandoned_identity",
                    self.predictive_o1_abandoned_identity,
                ),
                PacingField::u64(
                    "predictive_o1_abandoned_generation",
                    self.predictive_o1_abandoned_generation,
                ),
                PacingField::u64(
                    "predictive_o1_other_safe_abandonment",
                    self.predictive_o1_other_safe_abandonment,
                ),
                PacingField::u64("predictive_o1_failed", self.predictive_o1_failed),
                PacingField::u64(
                    "predictive_o1_invalid_stage_terminalized",
                    self.predictive_o1_invalid_stage_terminalized,
                ),
                PacingField::u64(
                    "predictive_o1_current_at_shutdown",
                    self.predictive_o1_current_at_shutdown,
                ),
                PacingField::u64(
                    "predictive_o1_active_entries",
                    self.predictive_o1_lifecycle.active_entries(),
                ),
                PacingField::u64(
                    "predictive_o1_peak_entries",
                    self.predictive_o1_lifecycle.peak_entries,
                ),
                PacingField::u64("predictive_o1_terminal_total", predictive_o1_terminal_total),
                PacingField::u64("predictive_o1_terminal_remainder", predictive_o1_remainder),
                PacingField::bool(
                    "predictive_o1_terminal_reconciled",
                    self.predictive_o1_created == predictive_o1_terminal_total,
                ),
                PacingField::u64(
                    "predictive_unbound_created",
                    self.predictive_unbound_created,
                ),
                PacingField::u64("predictive_unbound_ready", self.predictive_unbound_ready),
                PacingField::u64(
                    "predictive_bound_after_predecessor_pageflip",
                    self.predictive_bound_after_predecessor_pageflip,
                ),
                PacingField::u64(
                    "predictive_bound_after_render_completion",
                    self.predictive_bound_after_render_completion,
                ),
                PacingField::u64(
                    "predictive_binding_advanced_intervals",
                    self.predictive_binding_advanced_intervals,
                ),
                PacingField::u64(
                    "predictive_unbound_abandoned_identity",
                    self.predictive_unbound_abandoned_identity,
                ),
                PacingField::u64(
                    "predictive_unbound_abandoned_generation",
                    self.predictive_unbound_abandoned_generation,
                ),
                PacingField::u64(
                    "predictive_ready_submitted",
                    self.predictive_ready_submitted,
                ),
                PacingField::u64(
                    "predictive_ready_overtaken_ready",
                    self.predictive_ready_overtaken_ready,
                ),
                PacingField::u64(
                    "predictive_ready_overtaken_worker_queued",
                    self.predictive_ready_overtaken_worker_queued,
                ),
                PacingField::u64(
                    "predictive_ready_other_safe_abandonment",
                    self.predictive_ready_other_safe_abandonment,
                ),
                PacingField::u64("predictive_ready_failed", self.predictive_ready_failed),
                PacingField::u64(
                    "predictive_ready_current_at_shutdown",
                    self.predictive_ready_current_at_shutdown,
                ),
                PacingField::u64("normal_ready_wait_count", self.normal_ready_wait_count),
                PacingField::u64("ready_pull_in_attempts", self.ready_pull_in_attempts),
                PacingField::u64("ready_pull_in_successes", self.ready_pull_in_successes),
                PacingField::u64(
                    "ready_pull_in_rejected_too_late",
                    self.ready_pull_in_rejected_too_late,
                ),
                PacingField::u64(
                    "ready_pull_in_rejected_owned",
                    self.ready_pull_in_rejected_owned,
                ),
                PacingField::u64(
                    "ready_pull_in_rejected_identity",
                    self.ready_pull_in_rejected_identity,
                ),
                PacingField::u64(
                    "ready_pull_in_advanced_intervals",
                    self.ready_pull_in_advanced_intervals,
                ),
                PacingField::u64(
                    "scheduled_normal_target_count",
                    self.scheduled_normal_target_count,
                ),
                PacingField::u64(
                    "expired_deadline_wait_count",
                    self.expired_deadline_wait_count,
                ),
                PacingField::u64(
                    "repeated_immediate_timer_wake_count",
                    self.repeated_immediate_timer_wake_count,
                ),
                PacingField::u64(
                    "multiple_deadline_owner_violation_count",
                    self.multiple_deadline_owner_violation_count,
                ),
                PacingField::u64(
                    "adaptive_triple_entries_predicted",
                    self.adaptive_triple_entries_predicted,
                ),
                PacingField::u64(
                    "adaptive_triple_entries_proven_render_miss",
                    self.adaptive_triple_entries_proven_render_miss,
                ),
                PacingField::u64(
                    "adaptive_triple_entries_proven_submit_miss",
                    self.adaptive_triple_entries_proven_submit_miss,
                ),
                PacingField::u64(
                    "adaptive_triple_entries_proven_presentation_miss",
                    self.adaptive_triple_entries_proven_presentation_miss,
                ),
                PacingField::u64("adaptive_triple_exits", self.adaptive_triple_exits),
                PacingField::u64("pipeline_wait_refresh_deadline", self.pipeline_waits[0]),
                PacingField::u64("pipeline_wait_no_free_slot", self.pipeline_waits[1]),
                PacingField::u64(
                    "pipeline_wait_prepared_frame_exists",
                    self.pipeline_waits[2],
                ),
                PacingField::u64(
                    "pipeline_wait_future_primary_depth_full",
                    self.pipeline_waits[3],
                ),
                PacingField::u64(
                    "pipeline_wait_worker_queue_occupied",
                    self.pipeline_waits[4],
                ),
                PacingField::u64(
                    "pipeline_wait_kernel_commit_pending",
                    self.pipeline_waits[5],
                ),
                PacingField::u64("pipeline_wait_render_fence", self.pipeline_waits[6]),
                PacingField::u64("pipeline_wait_direct_steady_state", self.pipeline_waits[7]),
                PacingField::u64("pipeline_wait_compatibility_path", self.pipeline_waits[8]),
                PacingField::u64(
                    "pipeline_wait_triple_capability_unavailable",
                    self.pipeline_waits[9],
                ),
                PacingField::u64("sync_file_info_exact", self.sync_file_info_exact),
                PacingField::u64(
                    "sync_file_info_approximate",
                    self.sync_file_info_approximate,
                ),
                PacingField::u64(
                    "target_identity_reuse_after_abandonment",
                    target_identity_reuse_after_abandonment,
                ),
                PacingField::u64(
                    "physical_claim_overtake_ready",
                    self.physical_claim_overtake_ready,
                ),
                PacingField::u64(
                    "physical_claim_overtake_worker_queued",
                    self.physical_claim_overtake_worker_queued,
                ),
                PacingField::u64(
                    "physical_claim_overtake_recoveries",
                    self.physical_claim_overtake_recoveries,
                ),
                PacingField::u64(
                    "physical_claim_overtake_recovery_failures",
                    self.physical_claim_overtake_recovery_failures,
                ),
                PacingField::u64(
                    "physical_claim_fatal_violations",
                    self.physical_claim_fatal_violations,
                ),
                PacingField::u64(
                    "physical_claim_floor_corrections",
                    self.physical_claim_floor_corrections,
                ),
                PacingField::u64("scheduler_wakeup_lateness_p50_us", wake50),
                PacingField::u64("scheduler_wakeup_lateness_p95_us", wake95),
                PacingField::u64("scheduler_wakeup_lateness_p99_us", wake99),
                PacingField::u64("slot_hold_p50_us", slot50),
                PacingField::u64("slot_hold_p95_us", slot95),
                PacingField::u64("slot_hold_p99_us", slot99),
                PacingField::u64("ready_age_p50_us", ready50),
                PacingField::u64("ready_age_p95_us", ready95),
                PacingField::u64("ready_age_p99_us", ready99),
                PacingField::u64("target_error_p50_us", target50),
                PacingField::u64("target_error_p95_us", target95),
                PacingField::u64("target_error_p99_us", target99),
                PacingField::i64("target_error_signed_p50_us", target_signed50),
                PacingField::i64("target_error_signed_p95_us", target_signed95),
                PacingField::i64("target_error_signed_p99_us", target_signed99),
                PacingField::u64("target_interval_distance_p50", target_distance50),
                PacingField::u64("target_interval_distance_p95", target_distance95),
                PacingField::u64("target_interval_distance_p99", target_distance99),
                PacingField::u64("early_presentation_count", self.early_presentation_count),
                PacingField::u64("late_presentation_count", self.late_presentation_count),
                PacingField::u64(
                    "ready_waiting_for_target_count",
                    self.ready_waiting_for_target_count,
                ),
                PacingField::u64("ready_waiting_for_target_us_p50", ready_wait50),
                PacingField::u64("ready_waiting_for_target_us_p95", ready_wait95),
                PacingField::u64("ready_waiting_for_target_us_p99", ready_wait99),
                PacingField::u64(
                    "verbose_trace_dropped_entries",
                    self.trace
                        .as_ref()
                        .map_or(0, NativeTraceSink::dropped_entries)
                        .saturating_add(compositor_trace_dropped_entries),
                ),
                PacingField::u64("atomic_submit_p50_us", submit50),
                PacingField::u64("atomic_submit_p95_us", submit95),
                PacingField::u64("atomic_submit_p99_us", submit99),
                PacingField::u64("pageflip_interval_p50_us", pf50),
                PacingField::u64("pageflip_interval_p95_us", pf95),
                PacingField::u64("pageflip_interval_p99_us", pf99),
                PacingField::u64("active_pageflip_interval_p50_us", active_pf50),
                PacingField::u64("active_pageflip_interval_p95_us", active_pf95),
                PacingField::u64("active_pageflip_interval_p99_us", active_pf99),
                PacingField::u64("commit_to_present_p50_us", cp50),
                PacingField::u64("commit_to_present_p95_us", cp95),
                PacingField::u64("commit_to_present_p99_us", cp99),
                PacingField::u64("missed_refresh_1x", self.misses.missed_1x),
                PacingField::u64("missed_refresh_2x", self.misses.missed_2x),
                PacingField::u64("missed_refresh_3x_or_more", self.misses.missed_3x_or_more),
                PacingField::u64("idle_intervals_excluded", self.idle_intervals_excluded),
            ],
        )
    }
}
