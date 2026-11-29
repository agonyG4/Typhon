//! Pure timing planner for a phase-free VRR presentation window.
//!
//! A physical pageflip anchor supplies only the earliest physically valid
//! presentation time. After that lower bound, eligibility is continuous; this
//! planner does not model or advance a fixed-refresh phase.

use crate::native::presentation_deadline::MonotonicTimestampNs;
use crate::native::presentation_timing::PresentationTiming;
use std::time::Duration;

/// Shared immutable runtime flag for receipt capture and overlap admission.
/// The default permits only the guarded preparation path, not extra KMS credit.
pub fn experimental_render_overlap_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        render_overlap_flag(std::env::var_os("OBLIVION_ONE_VRR_RENDER_AHEAD").as_deref())
    })
}

fn render_overlap_flag(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|value| value == "on")
}

#[cfg(test)]
mod overlap_flag_tests {
    use super::render_overlap_flag;
    use std::ffi::OsStr;

    #[test]
    fn render_overlap_defaults_on_and_explicit_off_is_preserved() {
        assert!(render_overlap_flag(None));
        assert!(render_overlap_flag(Some(OsStr::new("on"))));
        for value in ["off", "", "invalid", "force"] {
            assert!(!render_overlap_flag(Some(OsStr::new(value))));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VrrWindowPlanInput {
    /// Timestamp of the latest matching, confirmed physical pageflip.
    pub anchor: MonotonicTimestampNs,
    /// Current monotonic time; must be at or after `anchor`.
    pub now: MonotonicTimestampNs,
    /// Optional client eligibility lower bound, never a refresh target.
    pub not_before: Option<MonotonicTimestampNs>,
    /// Physical interval implied by the display's maximum refresh rate.
    pub shortest_interval: Duration,
    /// Physical interval implied by the display's minimum VRR refresh, when
    /// known. A value not longer than `shortest_interval` is dropped.
    pub longest_interval: Option<Duration>,
}

/// Stateless planner for the timing bounds of one VRR window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VrrWindowPlanner;

impl VrrWindowPlanner {
    pub fn plan(input: VrrWindowPlanInput) -> Option<PresentationTiming> {
        if input.now < input.anchor || input.shortest_interval.is_zero() {
            return None;
        }

        // Timestamp values are nanoseconds in u64. Reject intervals that do
        // not fit instead of inheriting the fixed planner's saturating helper.
        let shortest_interval_ns = u64::try_from(input.shortest_interval.as_nanos()).ok()?;
        let earliest_present =
            MonotonicTimestampNs::new(input.anchor.get().checked_add(shortest_interval_ns)?);
        let logical_eligible = input
            .not_before
            .map_or(input.now, |not_before| input.now.max(not_before));
        let preferred_present = earliest_present.max(logical_eligible);
        let longest_interval = input
            .longest_interval
            .filter(|longest| *longest > input.shortest_interval);

        Some(PresentationTiming::VrrWindow {
            anchor: input.anchor,
            earliest_present,
            presentation_not_before: input.not_before,
            preferred_present,
            service_deadline: None,
            shortest_interval: input.shortest_interval,
            longest_interval,
        })
    }
}

/// A soft admission estimate only. It never authorizes a KMS submission,
/// reserves a physical opportunity, or arms a wake. Missing or stale
/// evidence falls back to the ordinary reactive path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VrrOverlapCostInput {
    pub now_ns: u64,
    pub anchor_ns: u64,
    pub shortest_interval_ns: u64,
    pub observed_upper_interval_ns: u64,
    pub preferred_present_ns: u64,
    pub render_p90_ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VrrOverlapCostDecision {
    pub remaining_ns: u64,
    pub max_lead_ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VrrOverlapCostRejection {
    InvalidEvidence,
    PreparationTooCheap,
    PredecessorAlreadyEligible,
    TooEarly,
}

/// Avoid trading a pre-render wait for a long READY wait. Only overlap when
/// measured preparation is material and the predecessor is close enough to
/// its expected physical completion. All margins are deliberately provisional.
pub fn qualify_overlap_cost(
    input: VrrOverlapCostInput,
) -> Result<VrrOverlapCostDecision, VrrOverlapCostRejection> {
    use VrrOverlapCostRejection::*;
    const MIN_USEFUL_RENDER_NS: u64 = 250_000;
    const PREDICTION_MARGIN_NS: u64 = 250_000;
    let period = input.shortest_interval_ns;
    if period == 0
        || input.now_ns < input.anchor_ns
        || input.observed_upper_interval_ns < period
        || input.observed_upper_interval_ns > period.saturating_add(period / 10)
    {
        return Err(InvalidEvidence);
    }
    if input.render_p90_ns < MIN_USEFUL_RENDER_NS {
        return Err(PreparationTooCheap);
    }
    let earliest = input.anchor_ns.checked_add(period).ok_or(InvalidEvidence)?;
    let upper = input
        .anchor_ns
        .checked_add(input.observed_upper_interval_ns)
        .and_then(|ns| ns.checked_add(PREDICTION_MARGIN_NS))
        .ok_or(InvalidEvidence)?;
    if input.preferred_present_ns > upper {
        return Err(InvalidEvidence);
    }
    // If the physical lower bound has passed, a DRM event may already be
    // queued. Service that event normally instead of speculating.
    if input.now_ns >= earliest {
        return Err(PredecessorAlreadyEligible);
    }
    let remaining_ns = upper - input.now_ns;
    let max_lead_ns = input
        .render_p90_ns
        .saturating_add(PREDICTION_MARGIN_NS)
        .min(period / 3);
    if remaining_ns > max_lead_ns {
        return Err(TooEarly);
    }
    Ok(VrrOverlapCostDecision {
        remaining_ns,
        max_lead_ns,
    })
}

/// The exact submitted primary whose completion authorizes a prepared VRR
/// successor. Output lifetime, clock generation and commit identity are
/// deliberately independent: matching a logical sequence alone is insufficient.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VrrOverlapPredecessor {
    pub output: crate::core::OutputId,
    pub output_generation: u64,
    pub transaction: std::num::NonZeroU64,
    pub token: crate::native::kms::PageFlipToken,
    pub opportunity: crate::native::buffering::PresentationOpportunityId,
}

/// Evidence for a speculative render, not a reservation or a submission permit.
/// The runtime must establish these facts from its authoritative pipeline view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VrrOverlapAdmission {
    pub confirmed_adaptive_sync: bool,
    pub predecessor_is_variable_composited: bool,
    pub worker_transport_healthy: bool,
    pub triple_slots_available: bool,
    pub new_owner_content: bool,
    pub no_prepared_primary: bool,
    pub no_queued_commit: bool,
    pub no_interactive_or_timed_work: bool,
    /// Stable, fresh owner cadence from commit observations, not pageflip cadence.
    pub stable_owner_interval: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VrrOverlapRejection {
    UnsafePipeline,
    CadenceNotNearCeiling,
    InvalidTiming,
    PredecessorMismatch,
    ClockOrSequenceMismatch,
}

/// Pure, unbound preparation contract. No fixed-vsync target, predicted
/// pageflip timestamp, KMS deadline or permission to queue another ioctl.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VrrOverlapIntent {
    predecessor: VrrOverlapPredecessor,
    admitted_at: MonotonicTimestampNs,
    shortest_interval: Duration,
    longest_interval: Option<Duration>,
}

impl VrrOverlapIntent {
    /// Initial conservative policy for qualification: only prepare a real
    /// new owner frame near the mode ceiling (within 10% of its interval).
    /// This threshold is provisional and does not alter the ordinary VRR path.
    pub fn prepare(
        predecessor: VrrOverlapPredecessor,
        admitted_at: MonotonicTimestampNs,
        shortest_interval: Duration,
        longest_interval: Option<Duration>,
        admission: VrrOverlapAdmission,
    ) -> Result<Self, VrrOverlapRejection> {
        use VrrOverlapRejection::*;
        if !admission.confirmed_adaptive_sync
            || !admission.predecessor_is_variable_composited
            || !admission.worker_transport_healthy
            || !admission.triple_slots_available
            || !admission.new_owner_content
            || !admission.no_prepared_primary
            || !admission.no_queued_commit
            || !admission.no_interactive_or_timed_work
        {
            return Err(UnsafePipeline);
        }
        let shortest = u64::try_from(shortest_interval.as_nanos()).map_err(|_| InvalidTiming)?;
        if shortest == 0
            || predecessor.output_generation == 0
            || predecessor.opportunity.clock_generation() == 0
            || predecessor.opportunity.sequence() == u64::MAX
        {
            return Err(InvalidTiming);
        }
        let owner = admission
            .stable_owner_interval
            .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
            .filter(|interval| *interval > 0)
            .ok_or(CadenceNotNearCeiling)?;
        if owner.abs_diff(shortest) > shortest / 10 {
            return Err(CadenceNotNearCeiling);
        }
        Ok(Self {
            predecessor,
            admitted_at,
            shortest_interval,
            longest_interval,
        })
    }

    pub const fn predecessor(self) -> VrrOverlapPredecessor {
        self.predecessor
    }

    /// Bind only after the exact predecessor physically completed and the
    /// authoritative clock advanced. The render may complete before or after
    /// that pageflip. Binding creates a fresh continuous VRR opportunity, not
    /// a grid successor of a predicted timestamp. Any intervening physical
    /// opportunity invalidates this intent rather than silently rebasing it.
    pub fn bind_after_pageflip(
        self,
        completed: VrrOverlapPredecessor,
        actual_presented_at: MonotonicTimestampNs,
        rendered_at: MonotonicTimestampNs,
        now: MonotonicTimestampNs,
        clock: &crate::native::presentation_deadline::PresentationDeadlinePlanner,
    ) -> Result<crate::native::buffering::PresentationOpportunity, VrrOverlapRejection> {
        use VrrOverlapRejection::*;
        if completed != self.predecessor {
            return Err(PredecessorMismatch);
        }
        if rendered_at < self.admitted_at || now < rendered_at || now < actual_presented_at {
            return Err(InvalidTiming);
        }
        let expected = crate::native::buffering::PresentationOpportunityId::new(
            completed.opportunity.clock_generation(),
            completed
                .opportunity
                .sequence()
                .checked_add(1)
                .ok_or(InvalidTiming)?,
        );
        if clock.next_variable_opportunity_id() != Some(expected)
            || clock.last_presented_at() != Some(actual_presented_at)
        {
            return Err(ClockOrSequenceMismatch);
        }
        let timing = VrrWindowPlanner::plan(VrrWindowPlanInput {
            anchor: actual_presented_at,
            now,
            not_before: None,
            shortest_interval: self.shortest_interval,
            longest_interval: self.longest_interval,
        })
        .ok_or(InvalidTiming)?;
        Ok(crate::native::buffering::PresentationOpportunity::new(
            expected, timing,
        ))
    }
}
