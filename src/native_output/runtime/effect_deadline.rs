//! Shadow deadline assessment for the GPU-cost subset. No scheduling,
//! KMS submission, fence readiness or ownership decisions are changed.
use crate::egl_renderer::GlesSceneFrameStats;
use crate::native_output::presentation::kms_timing::KmsSubmitWindow;
use oblivion_one::native::presentation_deadline::PresentationTarget;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Pressure {
    InsufficientEvidence,
    SubsetFitsSerialBudget,
    SubsetRequiresOverlapOrEarlierStart,
    SubsetExceedsCommitBudget,
}
impl Pressure {
    fn as_str(self) -> &'static str {
        match self {
            Self::InsufficientEvidence => "insufficient_evidence",
            Self::SubsetFitsSerialBudget => "subset_fits_serial_budget",
            Self::SubsetRequiresOverlapOrEarlierStart => "subset_requires_overlap_or_earlier_start",
            Self::SubsetExceedsCommitBudget => "subset_exceeds_commit_budget",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DeadlineAssessment {
    pressure: Pressure,
    unknown_passes: usize,
    commit_budget_ns: u64,
    serial_budget_ns: u64,
    subset_latest_start_ns: Option<u64>,
    shadow_start_ns: Option<u64>,
}

/// Only fixed targets known at render admission are comparable. Late-bound
/// O1 and VRR frames deliberately do not produce a fixed-deadline inference.
fn assess(
    target: PresentationTarget,
    window: KmsSubmitWindow,
    admitted_target: Option<PresentationTarget>,
    render_start_ns: u64,
    stats: &GlesSceneFrameStats,
) -> Option<DeadlineAssessment> {
    let admitted = admitted_target?;
    if target.estimated
        || admitted.estimated
        || admitted.identity() != target.identity()
        || admitted.presentation_time != target.presentation_time
        || admitted.physical_claim() != target.physical_claim()
        || window.target_presentation_ns() != target.presentation_time.get()
        || stats.effect_cost_eligible_passes == 0
        || stats.effect_cost_predicted_passes > stats.effect_cost_eligible_passes
        || stats.effect_cost_eligible_passes > stats.effect_passes_executed
    {
        return None;
    }
    let commit_deadline = window.commit_complete_deadline_ns();
    let serial_deadline = commit_deadline.saturating_sub(window.dispatch_budget_ns());
    let commit_budget_ns = commit_deadline.saturating_sub(render_start_ns);
    let serial_budget_ns = serial_deadline.saturating_sub(render_start_ns);
    let unknown_passes = stats.effect_passes_executed - stats.effect_cost_predicted_passes;
    let predicted = stats.effect_cost_predicted_ns;
    if stats.effect_cost_predicted_passes == 0 || predicted == 0 {
        return Some(DeadlineAssessment {
            pressure: Pressure::InsufficientEvidence,
            unknown_passes,
            commit_budget_ns,
            serial_budget_ns,
            subset_latest_start_ns: None,
            shadow_start_ns: None,
        });
    }
    let pressure = if predicted > commit_budget_ns {
        Pressure::SubsetExceedsCommitBudget
    } else if predicted > serial_budget_ns {
        Pressure::SubsetRequiresOverlapOrEarlierStart
    } else {
        Pressure::SubsetFitsSerialBudget
    };
    let latest = serial_deadline.saturating_sub(predicted);
    Some(DeadlineAssessment {
        pressure,
        unknown_passes,
        commit_budget_ns,
        serial_budget_ns,
        subset_latest_start_ns: Some(latest),
        // Do not add the subset to the end-to-end prediction: render fence
        // history already includes these passes. Never move a wake later.
        shadow_start_ns: Some(latest.min(admitted.render_start_deadline.get())),
    })
}

pub(super) fn observe_atomic_render(
    frame_id: u64,
    transaction_id: u64,
    target: PresentationTarget,
    window: KmsSubmitWindow,
    admitted_target: Option<PresentationTarget>,
    render_start_ns: u64,
    render_ahead: bool,
    stats: &GlesSceneFrameStats,
) {
    let Some((context_id, scope_id)) = stats.effect_cost_scope_identity else {
        return;
    };
    let Some(result) = assess(target, window, admitted_target, render_start_ns, stats) else {
        return;
    };
    eprintln!(
        "typhon effect: event=effect_deadline_shadow context_id={context_id} scope_id={scope_id} frame_id={frame_id} transaction_id={transaction_id} target_sequence={} target_presentation_ns={} render_ahead={render_ahead} render_start_ns={render_start_ns} planned_start_ns={} commit_deadline_ns={} dispatch_budget_ns={} apply_guard_ns={} predicted_passes={} eligible_passes={} unknown_passes={} predicted_subset_ns={} commit_budget_ns={} serial_budget_ns={} subset_latest_start_ns={:?} shadow_start_ns={:?} pressure={}",
        target.sequence,
        target.presentation_time.get(),
        admitted_target
            .expect("assessment requires admission target")
            .render_start_deadline
            .get(),
        window.commit_complete_deadline_ns(),
        window.dispatch_budget_ns(),
        window.apply_guard_ns(),
        stats.effect_cost_predicted_passes,
        stats.effect_cost_eligible_passes,
        result.unknown_passes,
        stats.effect_cost_predicted_ns,
        result.commit_budget_ns,
        result.serial_budget_ns,
        result.subset_latest_start_ns,
        result.shadow_start_ns,
        result.pressure.as_str()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::native::presentation_deadline::{
        MonotonicTimestampNs, PresentationTargetReason,
    };

    fn fixture() -> (PresentationTarget, KmsSubmitWindow, GlesSceneFrameStats) {
        let target = PresentationTarget {
            sequence: 3,
            clock_generation: 1,
            presentation_time: MonotonicTimestampNs::new(10_000_000),
            render_start_deadline: MonotonicTimestampNs::new(7_000_000),
            submit_not_before: MonotonicTimestampNs::new(6_000_000),
            reason: PresentationTargetReason::ReactiveDouble,
            estimated: false,
            refresh_interval: std::time::Duration::from_nanos(6_060_606),
            predicted_unreachable: false,
            physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                sequence: 3,
                clock_generation: 1,
                presentation_time: MonotonicTimestampNs::new(10_000_000),
            },
            selection_evidence: Default::default(),
        };
        let window = KmsSubmitWindow::try_new(10_000_000, 6_000_000, 500_000, 250_000).unwrap();
        let stats = GlesSceneFrameStats {
            effect_passes_executed: 8,
            effect_cost_eligible_passes: 6,
            effect_cost_predicted_passes: 4,
            effect_cost_predicted_ns: 1_000_000,
            ..Default::default()
        };
        (target, window, stats)
    }

    #[test]
    fn effect_deadline_shadow_distinguishes_serial_and_overlap_budgets() {
        let (target, window, mut stats) = fixture();
        let check = |stats: &GlesSceneFrameStats| {
            assess(target, window, Some(target), 7_000_000, stats).unwrap()
        };
        let result = check(&stats);
        assert_eq!(result.pressure, Pressure::SubsetFitsSerialBudget);
        assert_eq!(result.unknown_passes, 4);
        assert_eq!(result.serial_budget_ns, 2_250_000);
        assert_eq!(result.commit_budget_ns, 2_750_000);
        assert_eq!(result.shadow_start_ns, Some(7_000_000));
        stats.effect_cost_predicted_ns = 2_500_000;
        let result = check(&stats);
        assert_eq!(
            result.pressure,
            Pressure::SubsetRequiresOverlapOrEarlierStart
        );
        assert_eq!(result.shadow_start_ns, Some(6_750_000));
        stats.effect_cost_predicted_ns = 3_000_000;
        assert_eq!(check(&stats).pressure, Pressure::SubsetExceedsCommitBudget);
    }

    #[test]
    fn effect_deadline_shadow_rejects_late_binding_and_unknown_evidence() {
        let (mut target, window, mut stats) = fixture();
        let check = |target, admitted, stats: &GlesSceneFrameStats| {
            assess(target, window, admitted, 7_000_000, stats)
        };
        assert!(check(target, None, &stats).is_none());
        let mut other = target;
        other.sequence = 2;
        assert!(check(target, Some(other), &stats).is_none());
        other = target;
        other.clock_generation += 1;
        assert!(check(target, Some(other), &stats).is_none());
        other = target;
        other.presentation_time = MonotonicTimestampNs::new(9_000_000);
        assert!(check(target, Some(other), &stats).is_none());
        target.estimated = true;
        assert!(check(target, Some(target), &stats).is_none());
        target.estimated = false;
        stats.effect_cost_predicted_passes = 0;
        stats.effect_cost_predicted_ns = 0;
        let result = check(target, Some(target), &stats).unwrap();
        assert_eq!(result.pressure, Pressure::InsufficientEvidence);
        assert_eq!(result.shadow_start_ns, None);
        stats.effect_cost_eligible_passes = 0;
        assert!(check(target, Some(target), &stats).is_none());
    }

    #[test]
    fn effect_deadline_shadow_does_not_wrap_or_postpone_existing_start() {
        let (target, window, mut stats) = fixture();
        stats.effect_cost_predicted_ns = u64::MAX;
        let result = assess(target, window, Some(target), u64::MAX, &stats).unwrap();
        assert_eq!(result.commit_budget_ns, 0);
        assert_eq!(result.serial_budget_ns, 0);
        assert_eq!(result.shadow_start_ns, Some(0));
        assert_eq!(result.pressure, Pressure::SubsetExceedsCommitBudget);
    }
}
