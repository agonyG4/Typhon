use oblivion_one::native::adaptive_buffering::{AdaptiveBufferingController, RenderPrediction};
use oblivion_one::native::buffering::{
    O1AdmissionObservation, PipelineServiceEstimate, RELEASE_BAND_PERCENT,
};
use oblivion_one::native::presentation_deadline::{MonotonicTimestampNs, PresentationTarget};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct O1CycleDemandDecision {
    pub(super) overlap_required_ns: u64,
    pub(super) desired_credit_before: u8,
    pub(super) desired_credit_after: u8,
    pub(super) granted_extra_credit: bool,
    pub(super) revoked_extra_credit: bool,
}

pub(super) fn observe_current_o1_opportunity(
    adaptive_buffering: &mut AdaptiveBufferingController,
    predecessor: Option<PresentationTarget>,
    overlap_required_ns: u64,
    slack_ns: u64,
    refresh_interval: Duration,
) -> O1CycleDemandDecision {
    let refresh_ns = u64::try_from(refresh_interval.as_nanos()).unwrap_or(0);
    let release_band_ns = refresh_ns.saturating_mul(RELEASE_BAND_PERCENT) / 100;
    let desired_credit_before = adaptive_buffering.desired_credit();
    adaptive_buffering.observe_overlap_for_target_with_slack(
        predecessor,
        overlap_required_ns,
        slack_ns,
        release_band_ns,
    );
    let desired_credit_after = adaptive_buffering.desired_credit();
    O1CycleDemandDecision {
        overlap_required_ns,
        desired_credit_before,
        desired_credit_after,
        granted_extra_credit: desired_credit_before == 1 && desired_credit_after == 2,
        revoked_extra_credit: desired_credit_before == 2 && desired_credit_after == 1,
    }
}

/// A temporary admission ceiling, independent of the O1 demand estimator.
/// Force is an explicit validation policy, not an automatic latency policy.
pub(super) const fn queue_pressure_credit(
    requested: u8,
    policy: oblivion_one::native::adaptive_buffering::AdaptiveTripleBufferPolicy,
    congested: bool,
) -> u8 {
    use oblivion_one::native::adaptive_buffering::AdaptiveTripleBufferPolicy;
    if matches!(policy, AdaptiveTripleBufferPolicy::Off)
        || (matches!(policy, AdaptiveTripleBufferPolicy::Auto) && congested)
    {
        1
    } else if requested > 1 { 2 } else { 1 }
}

#[cfg(test)]
#[test]
fn queue_pressure_ceiling_preserves_demand_and_explicit_policy() {
    use oblivion_one::native::adaptive_buffering::AdaptiveTripleBufferPolicy::*;
    for requested in [1, 2] {
        assert_eq!(queue_pressure_credit(requested, Auto, true), 1);
        assert_eq!(queue_pressure_credit(requested, Auto, false), requested);
        assert_eq!(queue_pressure_credit(requested, Force, true), requested);
        assert_eq!(queue_pressure_credit(requested, Off, false), 1);
    }
}

/// Held credit is permission, not evidence that the next frame needs overlap.
pub(super) const fn new_render_ahead_required(
    desired_credit: u8,
    forced: bool,
    overlap_required_ns: u64,
) -> bool {
    desired_credit > 1 && (forced || overlap_required_ns > 0)
}

pub(super) fn admission_observation_for_frame(
    target: PresentationTarget,
    desired_credit: u8,
    owned_future_depth_before: u8,
    overlap_required_ns: u64,
    render_ahead: bool,
) -> O1AdmissionObservation {
    O1AdmissionObservation {
        opportunity: target.physical_claim().opportunity_id(),
        desired_credit,
        owned_future_depth_before,
        overlap_required_ns,
        used_extra_credit: render_ahead && desired_credit == 2 && owned_future_depth_before == 1,
    }
}

/// Measure both sides of the same physical successor deadline. Advisory
/// target metadata is not the authority for the predecessor timestamp.
pub(super) fn overlap_and_slack_for_current_opportunity(
    predecessor: Option<PresentationTarget>,
    refresh_interval: Duration,
    estimate: PipelineServiceEstimate,
) -> (u64, u64) {
    let Some(predecessor) = predecessor else {
        return (0, u64::MAX);
    };
    let predecessor_ns = predecessor.physical_claim().presentation_time.get();
    let Ok(refresh_ns) = u64::try_from(refresh_interval.as_nanos()) else {
        return (0, u64::MAX);
    };
    let Some(successor_ns) = predecessor_ns.checked_add(refresh_ns) else {
        return (0, u64::MAX);
    };
    let start_ns = estimate
        .latest_successor_render_start(MonotonicTimestampNs::new(successor_ns))
        .get();
    (
        predecessor_ns.saturating_sub(start_ns),
        start_ns.saturating_sub(predecessor_ns),
    )
}

pub(super) fn pipeline_service_estimate_for_prediction(
    prediction: &RenderPrediction,
) -> PipelineServiceEstimate {
    PipelineServiceEstimate::new(
        prediction.main_event_loop_wake_guard_ns,
        prediction.render_risk_ns,
        prediction.kms_dispatch_budget_ns,
        prediction.kms_apply_guard_ns,
    )
    .with_selected_end_to_end_service_ns(prediction.total_cost_ns)
}

#[cfg(test)]
mod tests {
    use super::{observe_current_o1_opportunity, overlap_and_slack_for_current_opportunity};
    use oblivion_one::native::adaptive_buffering::{
        AdaptiveBufferingController, AdaptiveTripleBufferPolicy, PredictionEstimatorMode,
        RenderPrediction, TripleCapability,
    };
    use oblivion_one::native::presentation_deadline::{
        MonotonicTimestampNs, PresentationTarget, PresentationTargetReason,
    };
    use std::time::Duration;

    fn predecessor() -> PresentationTarget {
        PresentationTarget {
            sequence: 41,
            presentation_time: MonotonicTimestampNs::new(10_000_000),
            submit_not_before: MonotonicTimestampNs::new(9_000_000),
            render_start_deadline: MonotonicTimestampNs::new(8_000_000),
            refresh_interval: Duration::from_nanos(8_333_333),
            reason: PresentationTargetReason::Normal,
            clock_generation: 7,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                sequence: 41,
                presentation_time: MonotonicTimestampNs::new(10_000_000),
                clock_generation: 7,
            },
            selection_evidence: Default::default(),
        }
    }

    #[test]
    fn held_credit_without_pressure_does_not_arm_new_render_ahead() {
        use super::new_render_ahead_required;
        assert!(!new_render_ahead_required(2, false, 0));
        assert!(new_render_ahead_required(2, false, 1));
        assert!(new_render_ahead_required(2, true, 0));
        assert!(!new_render_ahead_required(1, true, 1));
    }

    #[test]
    fn current_positive_opportunity_grants_capacity_before_same_admission() {
        let mut adaptive = AdaptiveBufferingController::new(AdaptiveTripleBufferPolicy::Auto);
        adaptive.apply_capability(TripleCapability::Capable);

        let decision = observe_current_o1_opportunity(
            &mut adaptive,
            Some(predecessor()),
            1_200_000,
            0,
            Duration::from_nanos(8_333_333),
        );

        assert_eq!(decision.desired_credit_before, 1);
        assert_eq!(decision.desired_credit_after, 2);
        assert!(decision.granted_extra_credit);
        assert!(
            decision.desired_credit_after > 1,
            "RenderAhead must be allowed in this decision"
        );

        let retry = observe_current_o1_opportunity(
            &mut adaptive,
            Some(predecessor()),
            0,
            u64::MAX,
            Duration::from_nanos(8_333_333),
        );
        assert_eq!(retry.desired_credit_before, 2);
        assert_eq!(retry.desired_credit_after, 2);
        assert!(!retry.granted_extra_credit);
        assert_eq!(adaptive.extra_credit_grants(), 1);
    }

    #[test]
    fn marginal_clean_opportunity_keeps_credit_two() {
        let mut adaptive = AdaptiveBufferingController::new(AdaptiveTripleBufferPolicy::Auto);
        adaptive.apply_capability(TripleCapability::Capable);
        // 6.8 ms refresh: successor slack is 300us, below the 5% band (340us).
        let refresh = Duration::from_micros(6_800);
        let estimate = super::pipeline_service_estimate_for_prediction(&selected_prediction());
        let (overlap_required_ns, slack_ns) =
            overlap_and_slack_for_current_opportunity(Some(predecessor()), refresh, estimate);
        assert_eq!(overlap_required_ns, 0);
        assert_eq!(slack_ns, 300_000);

        observe_current_o1_opportunity(
            &mut adaptive,
            Some(predecessor()),
            1_200_000,
            0,
            Duration::from_nanos(8_333_333),
        );
        let mut next = predecessor();
        next.sequence = 42;
        next.physical_claim.sequence = 42;
        let decision = observe_current_o1_opportunity(
            &mut adaptive,
            Some(next),
            overlap_required_ns,
            slack_ns,
            refresh,
        );

        assert_eq!(decision.desired_credit_before, 2);
        assert_eq!(decision.desired_credit_after, 2);
        assert!(!decision.revoked_extra_credit);
        assert_eq!(adaptive.extra_credit_revokes(), 0);
    }

    #[test]
    fn overlap_uses_physical_claim_even_when_advisory_metadata_differs() {
        let mut target = predecessor();
        target.presentation_time = MonotonicTimestampNs::new(50_000_000);
        let estimate = super::pipeline_service_estimate_for_prediction(&selected_prediction());
        assert_eq!(
            overlap_and_slack_for_current_opportunity(
                Some(target),
                Duration::from_millis(6),
                estimate
            ),
            (500_000, 0),
        );
        assert_eq!(
            overlap_and_slack_for_current_opportunity(
                Some(target),
                Duration::from_millis(7),
                estimate
            ),
            (0, 500_000),
        );
    }

    fn selected_prediction() -> RenderPrediction {
        RenderPrediction {
            ewma_render_ns: 10_000_000,
            upper_render_deviation_ns: 0,
            p90_recent_render_ns: 1_000_000,
            render_risk_ns: 10_000_000,
            p95_wake_lateness_ns: 1_000_000,
            p95_worker_submit_wake_lateness_ns: 1_000_000,
            p95_atomic_submit_ns: 1_000_000,
            p95_worker_queue_residency_ns: 0,
            p95_worker_pre_submit_ns: 0,
            p95_worker_dispatch_ns: 0,
            p95_atomic_ioctl_ns: 1_000_000,
            main_event_loop_wake_guard_ns: 1_000_000,
            kms_dispatch_budget_ns: 1_000_000,
            kms_apply_guard_ns: 1_000_000,
            kms_total_lead_ns: 2_000_000,
            p95_target_slip_ns: 0,
            exact_render_ready_risk_ns: 4_000_000,
            exact_queue_ready_risk_ns: 2_000_000,
            parallel_service_ns: 4_000_000,
            parallel_samples: 20,
            estimator_mode: PredictionEstimatorMode::WarmParallel,
            independent_total_cost_ns: 13_000_000,
            warm_parallel_total_cost_ns: 6_500_000,
            independent_p90_floor_ns: 3_000_000,
            worker_non_ioctl_lead_ns: 0,
            miss_recovery_remaining: 0,
            total_cost_ns: 6_500_000,
            sustained_total_cost_ns: 6_500_000,
            cold_wake_guard: false,
        }
    }

    #[test]
    fn o1_overlap_uses_selected_prediction_total_from_integration_boundary() {
        let prediction = selected_prediction();
        let estimate = super::pipeline_service_estimate_for_prediction(&prediction);
        let (overlap_required_ns, slack_ns) = overlap_and_slack_for_current_opportunity(
            Some(predecessor()),
            Duration::from_millis(6),
            estimate,
        );
        assert_eq!(slack_ns, 0);

        assert_eq!(estimate.end_to_end_service_ns(), 6_500_000);
        assert_eq!(
            estimate.latest_successor_render_start(MonotonicTimestampNs::new(16_000_000)),
            MonotonicTimestampNs::new(9_500_000)
        );
        assert_eq!(overlap_required_ns, 500_000);
    }
}
