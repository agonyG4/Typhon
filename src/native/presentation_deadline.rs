//! Presentation-clock identities and immutable render-start deadlines.
#![allow(dead_code)] // Wired into the native runtime in Task 12.

use std::time::Duration;

use crate::native::buffering::{
    OpportunityLease, OpportunityLeaseReason, PresentationOpportunity, PresentationOpportunityId,
};

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonotonicTimestampNs(u64);

impl MonotonicTimestampNs {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub(crate) fn checked_add(self, duration: Duration) -> Option<Self> {
        self.0
            .checked_add(duration_ns(duration))
            .map(MonotonicTimestampNs)
    }

    pub(crate) fn saturating_sub_duration(self, duration: Duration) -> Self {
        Self(self.0.saturating_sub(duration_ns(duration)))
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationTargetReason {
    ReactiveDouble,
    Normal,
    PredictedPressure,
    ProvenReadinessMiss,
    ForcedValidation,
    CommitTiming,
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationTargetAuthority {
    Advisory,
    Reserved,
}

#[doc(hidden)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TargetSelectionEvidence {
    /// First refresh which the prediction considers feasible for this work.
    /// This may be later than the physical cadence opportunity being pursued.
    pub earliest_feasible_sequence: u64,
    pub binding: bool,
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrimaryRefreshClaim {
    pub sequence: u64,
    pub presentation_time: MonotonicTimestampNs,
    pub clock_generation: u64,
}

pub type PrimaryRefreshFrontier = PrimaryRefreshClaim;

impl PrimaryRefreshClaim {
    pub const fn identity(self) -> (u64, u64) {
        (self.clock_generation, self.sequence)
    }

    pub const fn opportunity_id(self) -> crate::native::buffering::PresentationOpportunityId {
        crate::native::buffering::PresentationOpportunityId::new(
            self.clock_generation,
            self.sequence,
        )
    }

    pub fn successor(self, refresh_interval: Duration) -> Option<Self> {
        Some(Self {
            sequence: self.sequence.checked_add(1)?,
            presentation_time: self.presentation_time.checked_add(refresh_interval)?,
            clock_generation: self.clock_generation,
        })
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentationTarget {
    /// Physical fixed-vsync opportunity being pursued by this target.
    pub sequence: u64,
    pub presentation_time: MonotonicTimestampNs,
    pub submit_not_before: MonotonicTimestampNs,
    pub render_start_deadline: MonotonicTimestampNs,
    pub refresh_interval: Duration,
    pub reason: PresentationTargetReason,
    pub clock_generation: u64,
    pub estimated: bool,
    /// The prediction says this selected cadence opportunity may be missed.
    pub predicted_unreachable: bool,
    pub physical_claim: PrimaryRefreshClaim,
    pub selection_evidence: TargetSelectionEvidence,
}

impl PresentationTarget {
    pub const fn sequence(self) -> u64 {
        self.sequence
    }

    pub const fn identity(self) -> (u64, u64) {
        (self.clock_generation, self.sequence)
    }

    pub const fn physical_claim(self) -> PrimaryRefreshClaim {
        self.physical_claim
    }

    pub const fn selection_evidence(self) -> TargetSelectionEvidence {
        self.selection_evidence
    }

    pub const fn render_start_deadline(self) -> MonotonicTimestampNs {
        self.render_start_deadline
    }

    pub const fn submit_not_before(self) -> MonotonicTimestampNs {
        self.submit_not_before
    }

    pub const fn predicted_unreachable(self) -> bool {
        self.predicted_unreachable
    }

    pub const fn authority(self) -> PresentationTargetAuthority {
        match self.reason {
            PresentationTargetReason::ReactiveDouble => PresentationTargetAuthority::Advisory,
            PresentationTargetReason::Normal
            | PresentationTargetReason::PredictedPressure
            | PresentationTargetReason::ProvenReadinessMiss
            | PresentationTargetReason::ForcedValidation
            | PresentationTargetReason::CommitTiming => PresentationTargetAuthority::Reserved,
        }
    }

    pub const fn is_binding(self) -> bool {
        matches!(self.authority(), PresentationTargetAuthority::Reserved)
    }

    pub const fn opportunity(self) -> PresentationOpportunity {
        PresentationOpportunity::fixed_vsync(
            crate::native::buffering::PresentationOpportunityId::new(
                self.clock_generation,
                self.sequence,
            ),
            self.presentation_time,
            self.refresh_interval,
        )
    }

    pub const fn physical_opportunity(self) -> PresentationOpportunity {
        PresentationOpportunity::fixed_vsync(
            self.physical_claim.opportunity_id(),
            self.physical_claim.presentation_time,
            self.refresh_interval,
        )
    }

    pub const fn opportunity_lease(self) -> OpportunityLease {
        let reason = match self.reason {
            PresentationTargetReason::ReactiveDouble => OpportunityLeaseReason::VisualWork,
            PresentationTargetReason::Normal => OpportunityLeaseReason::VisualWork,
            PresentationTargetReason::PredictedPressure => OpportunityLeaseReason::RenderAhead,
            PresentationTargetReason::ProvenReadinessMiss => OpportunityLeaseReason::Recovery,
            PresentationTargetReason::ForcedValidation => OpportunityLeaseReason::ForcedValidation,
            PresentationTargetReason::CommitTiming => OpportunityLeaseReason::CommitTiming,
        };
        OpportunityLease::arm(self.physical_opportunity(), reason)
    }
}

/// Service which remains after a frame has completed rendering and before its
/// primary KMS commit can become physically effective.
///
/// Render risk, the main-loop render-start guard, and queue residency are
/// intentionally absent: they have already been paid or are an overlappable
/// waiting dimension by the time the frame is READY.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadyPresentationServiceEstimate {
    pub kms_dispatch_budget_ns: u64,
    pub kms_apply_guard_ns: u64,
}

impl ReadyPresentationServiceEstimate {
    pub const fn new(kms_dispatch_budget_ns: u64, kms_apply_guard_ns: u64) -> Self {
        Self {
            kms_dispatch_budget_ns,
            kms_apply_guard_ns,
        }
    }

    pub const fn total_ns(self) -> u64 {
        self.kms_dispatch_budget_ns
            .saturating_add(self.kms_apply_guard_ns)
    }
}

/// An explicit replacement of a still-unsubmitted READY frame's physical
/// presentation target.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadyTargetPullIn {
    abandoned_target: PresentationTarget,
    replacement_target: PresentationTarget,
}

impl ReadyTargetPullIn {
    pub const fn abandoned_target(self) -> PresentationTarget {
        self.abandoned_target
    }

    pub const fn replacement_target(self) -> PresentationTarget {
        self.replacement_target
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct PresentationDeadlinePlanner {
    clock_generation: u64,
    last_presented_sequence: u64,
    last_presented_at: Option<MonotonicTimestampNs>,
    refresh_interval: Duration,
    scheduled: Option<PresentationTarget>,
    pre_render_abandoned: u64,
    target_identity_reuse_after_abandonment: u64,
    last_abandoned_target_identity: Option<(u64, u64)>,
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedPhysicalPresentation {
    claim: PrimaryRefreshClaim,
}

impl PreparedPhysicalPresentation {
    pub const fn claim(self) -> PrimaryRefreshClaim {
        self.claim
    }

    pub const fn logical_sequence(self) -> u64 {
        self.claim.sequence
    }

    /// Two primary pageflips can never complete on the same refresh, so the
    /// claim of a primary pageflip is at least one refresh after the previous
    /// primary claim. Rounding a jittered or receive-based timestamp estimate
    /// to the nearest refresh can land on the previous sequence; this floors
    /// the claim instead of reporting a regression. Returns `None` when the
    /// claim is already strictly later or belongs to another clock generation.
    pub fn strictly_after_primary(self, previous: PrimaryRefreshClaim) -> Option<Self> {
        if previous.clock_generation != self.claim.clock_generation {
            return None;
        }
        let sequence = self.claim.sequence.max(previous.sequence.checked_add(1)?);
        let presentation_time = self.claim.presentation_time.max(MonotonicTimestampNs::new(
            previous.presentation_time.get().checked_add(1)?,
        ));
        if sequence == self.claim.sequence && presentation_time == self.claim.presentation_time {
            return None;
        }
        Some(Self {
            claim: PrimaryRefreshClaim {
                sequence,
                presentation_time,
                clock_generation: self.claim.clock_generation,
            },
        })
    }

    /// Keep a planner anchor from falling behind a primary claim that the
    /// swapchain already recorded.
    pub fn no_earlier_than(self, claim: PrimaryRefreshClaim) -> Self {
        if claim.clock_generation != self.claim.clock_generation {
            return self;
        }
        Self {
            claim: PrimaryRefreshClaim {
                sequence: self.claim.sequence.max(claim.sequence),
                presentation_time: self.claim.presentation_time.max(claim.presentation_time),
                clock_generation: self.claim.clock_generation,
            },
        }
    }
}

impl PresentationDeadlinePlanner {
    pub fn new(refresh_interval: Duration) -> Self {
        Self {
            clock_generation: 1,
            last_presented_sequence: 0,
            last_presented_at: None,
            refresh_interval: nonzero_refresh(refresh_interval),
            scheduled: None,
            pre_render_abandoned: 0,
            target_identity_reuse_after_abandonment: 0,
            last_abandoned_target_identity: None,
        }
    }

    pub fn prepare_presented(
        &self,
        presented_at: MonotonicTimestampNs,
    ) -> PreparedPhysicalPresentation {
        let logical_sequence = self
            .last_presented_at
            .map(|previous| {
                let elapsed = presented_at.get().saturating_sub(previous.get());
                let refresh_ns = duration_ns(self.refresh_interval).max(1);
                // A completion stamped with the vblank already recorded stays on
                // that sequence. NVIDIA completes cursor-only commits right away
                // with the current vblank's timestamp; counting them as a new
                // refresh made the next primary look one vblank late.
                let intervals = elapsed
                    .saturating_add(refresh_ns / 2)
                    .checked_div(refresh_ns)
                    .unwrap_or(1);
                self.last_presented_sequence.saturating_add(intervals)
            })
            .unwrap_or_else(|| self.last_presented_sequence.saturating_add(1));
        PreparedPhysicalPresentation {
            claim: PrimaryRefreshClaim {
                sequence: logical_sequence,
                presentation_time: presented_at,
                clock_generation: self.clock_generation,
            },
        }
    }

    pub fn prepare_variable_presented(
        &self,
        presented_at: MonotonicTimestampNs,
    ) -> Option<PreparedPhysicalPresentation> {
        let sequence = self.last_presented_sequence.checked_add(1)?;
        Some(PreparedPhysicalPresentation {
            claim: PrimaryRefreshClaim {
                sequence,
                presentation_time: presented_at,
                clock_generation: self.clock_generation,
            },
        })
    }

    /// Timestamp of the latest committed physical presentation.
    pub const fn last_presented_at(&self) -> Option<MonotonicTimestampNs> {
        self.last_presented_at
    }

    /// Returns the identity candidate for the next variable physical
    /// presentation without reserving or consuming it.
    pub fn next_variable_opportunity_id(&self) -> Option<PresentationOpportunityId> {
        Some(PresentationOpportunityId::new(
            self.clock_generation,
            self.last_presented_sequence.checked_add(1)?,
        ))
    }

    pub fn commit_presented(&mut self, prepared: PreparedPhysicalPresentation) -> u64 {
        let logical_sequence = prepared.logical_sequence();
        self.last_presented_sequence = logical_sequence;
        self.last_presented_at = Some(prepared.claim.presentation_time);
        if let Some(abandoned) = self.scheduled.take() {
            self.pre_render_abandoned = self.pre_render_abandoned.saturating_add(1);
            self.last_abandoned_target_identity = Some(abandoned.physical_claim().identity());
        }
        logical_sequence
    }

    pub fn note_presented(&mut self, presented_at: MonotonicTimestampNs) -> u64 {
        self.commit_presented(self.prepare_presented(presented_at))
    }

    pub fn plan_normal(
        &mut self,
        now: MonotonicTimestampNs,
        predicted_total_cost: Duration,
    ) -> Option<PresentationTarget> {
        let ready_at = now.checked_add(predicted_total_cost)?;
        let (sequence, presentation_time, estimated) = self.earliest_reachable(ready_at)?;
        let target = self.make_target(
            sequence,
            presentation_time,
            predicted_total_cost,
            PresentationTargetReason::Normal,
            estimated,
            false,
            if estimated {
                MonotonicTimestampNs::new(0)
            } else {
                submit_not_before(presentation_time, self.refresh_interval)
            },
        );
        self.scheduled = Some(target);
        Some(target)
    }

    /// Select the first refresh target which is both reachable after the
    /// predicted render cost and not earlier than a surface Commit Timing
    /// request.  The request is therefore a presentation lower bound, not a
    /// timer which releases work at the last possible instant.
    pub fn plan_not_before(
        &mut self,
        now: MonotonicTimestampNs,
        requested_target: MonotonicTimestampNs,
        predicted_total_cost: Duration,
    ) -> Option<PresentationTarget> {
        let ready_at = now.checked_add(predicted_total_cost)?;
        let feasible = self.earliest_reachable(ready_at)?;
        let earliest_feasible_sequence = feasible.0;
        let (sequence, presentation_time, estimated) =
            if requested_target <= ready_at || (!feasible.2 && requested_target <= feasible.1) {
                feasible
            } else {
                self.earliest_reachable(requested_target)?
            };
        let mut target = self.make_target(
            sequence,
            presentation_time,
            predicted_total_cost,
            PresentationTargetReason::CommitTiming,
            estimated,
            false,
            if estimated {
                now
            } else {
                submit_not_before(presentation_time, self.refresh_interval)
            },
        );
        target.selection_evidence.earliest_feasible_sequence = earliest_feasible_sequence;
        self.scheduled = Some(target);
        Some(target)
    }

    pub fn reactive_target(
        &self,
        now: MonotonicTimestampNs,
        predicted_total_cost: Duration,
    ) -> Option<PresentationTarget> {
        let ready_at = now.checked_add(predicted_total_cost)?;
        let selected = self.first_future_refresh(now)?;
        let earliest_feasible_sequence =
            self.prediction_feasible_opportunity(selected, ready_at)?.0;
        let (sequence, presentation_time, estimated) = selected;
        let physical_claim = PrimaryRefreshClaim {
            sequence,
            presentation_time,
            clock_generation: self.clock_generation,
        };
        Some(PresentationTarget {
            sequence,
            presentation_time,
            submit_not_before: now,
            // Reactive Double pursues the nearest future physical opportunity
            // and starts immediately. Risk evidence must not gate render start.
            render_start_deadline: now,
            refresh_interval: self.refresh_interval,
            reason: PresentationTargetReason::ReactiveDouble,
            clock_generation: self.clock_generation,
            estimated,
            predicted_unreachable: ready_at > presentation_time,
            physical_claim,
            selection_evidence: TargetSelectionEvidence {
                earliest_feasible_sequence,
                binding: false,
            },
        })
    }

    /// Select the first physical refresh opportunity strictly after an
    /// already-selected target. The lower bound is an ordering constraint,
    /// while prediction feasibility is recorded separately.
    pub fn reactive_target_after(
        &self,
        now: MonotonicTimestampNs,
        predicted_total_cost: Duration,
        lower_bound: PresentationTarget,
    ) -> Option<PresentationTarget> {
        let ready_at = now.checked_add(predicted_total_cost)?;
        let lower_bound = self
            .is_current(lower_bound)
            .then(|| self.physical_predecessor_for(lower_bound));
        let selected = match lower_bound {
            Some(lower_bound) => {
                self.first_future_refresh_after(now, lower_bound.physical_claim())?
            }
            None => self.first_future_refresh(now)?,
        };
        let earliest_feasible_sequence =
            self.prediction_feasible_opportunity(selected, ready_at)?.0;
        let (sequence, presentation_time, estimated) = selected;
        let physical_claim = PrimaryRefreshClaim {
            sequence,
            presentation_time,
            clock_generation: self.clock_generation,
        };
        Some(PresentationTarget {
            sequence,
            presentation_time,
            submit_not_before: now,
            render_start_deadline: now,
            refresh_interval: self.refresh_interval,
            reason: PresentationTargetReason::ReactiveDouble,
            clock_generation: self.clock_generation,
            estimated,
            predicted_unreachable: ready_at > presentation_time,
            physical_claim,
            selection_evidence: TargetSelectionEvidence {
                earliest_feasible_sequence,
                binding: false,
            },
        })
    }

    /// Replan a scheduled target which has fallen behind an already-owned
    /// future target. A later protocol lower bound remains a valid lower
    /// bound, so preserving the target reason is safe.
    pub fn plan_successor_after(
        &mut self,
        lower_bound: PresentationTarget,
        now: MonotonicTimestampNs,
        predicted_total_cost: Duration,
        reason: PresentationTargetReason,
    ) -> Option<PresentationTarget> {
        if !self.is_current(lower_bound) {
            return None;
        }
        let lower_bound = self.physical_predecessor_for(lower_bound);
        let ready_at = now.checked_add(predicted_total_cost)?;
        let selected = self.first_future_refresh_after(now, lower_bound.physical_claim())?;
        let earliest_feasible_sequence =
            self.prediction_feasible_opportunity(selected, ready_at)?.0;
        let (sequence, presentation_time, estimated) = selected;
        let predicted_unreachable = ready_at > presentation_time;
        let submit_not_before = if estimated || reason == PresentationTargetReason::ReactiveDouble {
            now
        } else {
            submit_not_before(presentation_time, self.refresh_interval)
        };
        let target = self.make_target(
            sequence,
            presentation_time,
            predicted_total_cost,
            reason,
            estimated,
            predicted_unreachable,
            submit_not_before,
        );
        let target = PresentationTarget {
            selection_evidence: TargetSelectionEvidence {
                earliest_feasible_sequence,
                binding: reason != PresentationTargetReason::ReactiveDouble,
            },
            ..target
        };
        self.scheduled = Some(target);
        Some(target)
    }

    pub const fn scheduled_target(&self) -> Option<PresentationTarget> {
        self.scheduled
    }

    pub fn clear_scheduled_target(&mut self) {
        self.scheduled = None;
    }

    /// End a target that has not entered rendering.  The caller must allocate
    /// a new target identity; this method never retargets the old value.
    pub fn abandon_scheduled_target(&mut self) -> Option<PresentationTarget> {
        let target = self.scheduled.take()?;
        self.pre_render_abandoned = self.pre_render_abandoned.saturating_add(1);
        self.last_abandoned_target_identity = Some(target.physical_claim().identity());
        Some(target)
    }

    pub const fn pre_render_abandoned(&self) -> u64 {
        self.pre_render_abandoned
    }

    pub const fn target_identity_reuse_after_abandonment(&self) -> u64 {
        self.target_identity_reuse_after_abandonment
    }

    pub fn plan_render_ahead(
        &mut self,
        pending: PresentationTarget,
        now: MonotonicTimestampNs,
        predicted_total_cost: Duration,
        reason: PresentationTargetReason,
    ) -> Option<PresentationTarget> {
        if !self.is_current(pending) {
            return None;
        }
        let predecessor = self.physical_predecessor_for(pending);
        let sequence = predecessor.sequence.checked_add(1)?;
        let presentation_time = predecessor
            .presentation_time
            .checked_add(predecessor.refresh_interval)?;
        let ready_at = now.checked_add(predicted_total_cost)?;
        let unreachable = ready_at > presentation_time;
        if unreachable
            && !matches!(
                reason,
                PresentationTargetReason::PredictedPressure
                    | PresentationTargetReason::ProvenReadinessMiss
                    | PresentationTargetReason::ForcedValidation
            )
        {
            return None;
        }
        let selected = (sequence, presentation_time, predecessor.estimated);
        let earliest_feasible_sequence =
            self.prediction_feasible_opportunity(selected, ready_at)?.0;
        let target = self.make_target(
            sequence,
            presentation_time,
            predicted_total_cost,
            reason,
            predecessor.estimated,
            unreachable,
            predecessor
                .presentation_time
                .checked_add(SUBMIT_NOT_BEFORE_GUARD)
                .unwrap_or(predecessor.presentation_time),
        );
        let target = PresentationTarget {
            selection_evidence: TargetSelectionEvidence {
                earliest_feasible_sequence,
                binding: reason != PresentationTargetReason::ReactiveDouble,
            },
            ..target
        };
        self.scheduled = Some(target);
        Some(target)
    }

    pub fn reschedule_earlier(
        &mut self,
        target: PresentationTarget,
        predicted_total_cost: Duration,
    ) -> PresentationTarget {
        if !self.is_current(target) {
            return target;
        }
        let candidate = target
            .presentation_time
            .saturating_sub_duration(predicted_total_cost);
        let updated = PresentationTarget {
            render_start_deadline: candidate.min(target.render_start_deadline),
            ..target
        };
        self.scheduled = Some(updated);
        updated
    }

    /// Find an earlier physical opportunity for a frame which is already
    /// READY. The caller must separately preflight and commit the ownership
    /// transition in the output pipeline.
    pub fn ready_target_pull_in(
        &self,
        now: MonotonicTimestampNs,
        remaining_service: ReadyPresentationServiceEstimate,
        physical_frontier: PrimaryRefreshClaim,
        current_target: PresentationTarget,
    ) -> Option<ReadyTargetPullIn> {
        if !self.is_current(current_target)
            || !current_target.is_binding()
            || current_target.sequence != current_target.physical_claim.sequence
            || current_target.presentation_time != current_target.physical_claim.presentation_time
            || physical_frontier.clock_generation != self.clock_generation
            || current_target.physical_claim().clock_generation != self.clock_generation
            || !claim_is_strictly_later(current_target.physical_claim(), physical_frontier)
        {
            return None;
        }
        let ready_at = now.checked_add(Duration::from_nanos(remaining_service.total_ns()))?;
        let candidate = self.earliest_reachable_after_claim(ready_at, physical_frontier)?;
        if !claim_is_strictly_earlier(candidate, current_target.physical_claim()) {
            return None;
        }
        let replacement_target = PresentationTarget {
            sequence: candidate.sequence,
            presentation_time: candidate.presentation_time,
            // A READY frame has no render-start gate. Its submit window is
            // rebuilt by the Atomic output owner from this immediate lower
            // bound and the current KMS timing authorities.
            submit_not_before: now,
            render_start_deadline: now,
            refresh_interval: self.refresh_interval,
            reason: current_target.reason,
            clock_generation: self.clock_generation,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: candidate,
            selection_evidence: TargetSelectionEvidence {
                earliest_feasible_sequence: candidate.sequence,
                binding: true,
            },
        };
        Some(ReadyTargetPullIn {
            abandoned_target: current_target,
            replacement_target,
        })
    }

    pub fn invalidate(&mut self, refresh_interval: Duration) {
        self.clock_generation = self.clock_generation.checked_add(1).unwrap_or(1);
        self.last_presented_sequence = 0;
        self.last_presented_at = None;
        self.refresh_interval = nonzero_refresh(refresh_interval);
        if self.scheduled.take().is_some() {
            self.pre_render_abandoned = self.pre_render_abandoned.saturating_add(1);
        }
    }

    pub const fn is_current(&self, target: PresentationTarget) -> bool {
        target.clock_generation == self.clock_generation
    }

    fn physical_predecessor_for(&self, target: PresentationTarget) -> PresentationTarget {
        let Some(frontier) = self.primary_refresh_frontier(target) else {
            return target;
        };
        PresentationTarget {
            sequence: frontier.sequence,
            presentation_time: frontier.presentation_time,
            submit_not_before: frontier.presentation_time,
            render_start_deadline: frontier.presentation_time,
            refresh_interval: self.refresh_interval,
            reason: PresentationTargetReason::Normal,
            clock_generation: frontier.clock_generation,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: frontier,
            selection_evidence: TargetSelectionEvidence {
                earliest_feasible_sequence: frontier.sequence,
                binding: false,
            },
        }
    }

    pub fn primary_refresh_frontier(
        &self,
        future_primary: PresentationTarget,
    ) -> Option<PrimaryRefreshFrontier> {
        if !self.is_current(future_primary) {
            return None;
        }
        Some(future_primary.physical_claim())
    }

    /// The first refresh strictly after `now` and the refresh interval, both
    /// in nanoseconds. None until a presentation has anchored the cadence.
    pub fn next_anchored_refresh_ns(&self, now: MonotonicTimestampNs) -> Option<(u64, u64)> {
        let (_, at, estimated) = self.first_future_refresh(now)?;
        (!estimated).then(|| (at.get(), duration_ns(self.refresh_interval).max(1)))
    }

    /// Select the first fixed-vsync opportunity strictly after `now`.
    /// Prediction is intentionally not an input to cadence selection.
    fn first_future_refresh(
        &self,
        now: MonotonicTimestampNs,
    ) -> Option<(u64, MonotonicTimestampNs, bool)> {
        let Some(anchor) = self.last_presented_at else {
            return Some((
                self.last_presented_sequence.checked_add(1)?,
                now.checked_add(self.refresh_interval)?,
                true,
            ));
        };
        let refresh_ns = duration_ns(self.refresh_interval).max(1);
        let intervals = now
            .get()
            .saturating_sub(anchor.get())
            .checked_div(refresh_ns)?
            .checked_add(1)?;
        Some((
            self.last_presented_sequence.checked_add(intervals)?,
            MonotonicTimestampNs::new(
                anchor
                    .get()
                    .checked_add(intervals.checked_mul(refresh_ns)?)?,
            ),
            false,
        ))
    }

    /// Select the first fixed-vsync opportunity strictly after both `now`
    /// and an existing physical claim.
    fn first_future_refresh_after(
        &self,
        now: MonotonicTimestampNs,
        lower_bound: PrimaryRefreshClaim,
    ) -> Option<(u64, MonotonicTimestampNs, bool)> {
        if lower_bound.clock_generation != self.clock_generation {
            return self.first_future_refresh(now);
        }

        let threshold =
            MonotonicTimestampNs::new(now.get().max(lower_bound.presentation_time.get()));
        if self.last_presented_at.is_none() {
            let refresh_ns = duration_ns(self.refresh_interval).max(1);
            let intervals = threshold
                .get()
                .saturating_sub(lower_bound.presentation_time.get())
                .checked_div(refresh_ns)?
                .checked_add(1)?;
            return Some((
                lower_bound.sequence.checked_add(intervals)?,
                MonotonicTimestampNs::new(
                    lower_bound
                        .presentation_time
                        .get()
                        .checked_add(intervals.checked_mul(refresh_ns)?)?,
                ),
                true,
            ));
        }

        let (mut sequence, mut presentation_time, estimated) =
            self.first_future_refresh(threshold)?;
        let refresh_ns = duration_ns(self.refresh_interval).max(1);
        let sequence_steps = if sequence <= lower_bound.sequence {
            lower_bound.sequence.checked_sub(sequence)?.checked_add(1)?
        } else {
            0
        };
        let time_steps = if presentation_time <= lower_bound.presentation_time {
            lower_bound
                .presentation_time
                .get()
                .checked_sub(presentation_time.get())?
                .checked_div(refresh_ns)?
                .checked_add(1)?
        } else {
            0
        };
        let steps = sequence_steps.max(time_steps);
        if steps > 0 {
            sequence = sequence.checked_add(steps)?;
            presentation_time = MonotonicTimestampNs::new(
                presentation_time
                    .get()
                    .checked_add(steps.checked_mul(refresh_ns)?)?,
            );
        }
        Some((sequence, presentation_time, estimated))
    }

    fn prediction_feasible_opportunity(
        &self,
        selected: (u64, MonotonicTimestampNs, bool),
        ready_at: MonotonicTimestampNs,
    ) -> Option<(u64, MonotonicTimestampNs, bool)> {
        if ready_at <= selected.1 {
            return Some(selected);
        }
        let refresh_ns = duration_ns(self.refresh_interval).max(1);
        let intervals = (ready_at.get() - selected.1.get()).div_ceil(refresh_ns);
        Some((
            selected.0.checked_add(intervals)?,
            MonotonicTimestampNs::new(
                selected
                    .1
                    .get()
                    .checked_add(intervals.checked_mul(refresh_ns)?)?,
            ),
            selected.2,
        ))
    }

    fn earliest_reachable(
        &self,
        ready_at: MonotonicTimestampNs,
    ) -> Option<(u64, MonotonicTimestampNs, bool)> {
        let refresh_ns = duration_ns(self.refresh_interval);
        let Some(anchor) = self.last_presented_at else {
            return ready_at
                .checked_add(self.refresh_interval)
                .map(|time| (self.last_presented_sequence.saturating_add(1), time, true));
        };
        let delta = ready_at.get().saturating_sub(anchor.get());
        let intervals = delta.div_ceil(refresh_ns).max(1);
        let sequence = self.last_presented_sequence.checked_add(intervals)?;
        let presentation_time = anchor
            .get()
            .checked_add(intervals.checked_mul(refresh_ns)?)
            .map(MonotonicTimestampNs)?;
        Some((sequence, presentation_time, false))
    }

    fn earliest_reachable_after_claim(
        &self,
        ready_at: MonotonicTimestampNs,
        frontier: PrimaryRefreshClaim,
    ) -> Option<PrimaryRefreshClaim> {
        let refresh_ns = duration_ns(self.refresh_interval).max(1);
        let mut sequence = frontier.sequence.checked_add(1)?;
        let mut presentation_time = frontier
            .presentation_time
            .checked_add(self.refresh_interval)?;
        if presentation_time < ready_at {
            let intervals = (ready_at.get() - presentation_time.get()).div_ceil(refresh_ns);
            sequence = sequence.checked_add(intervals)?;
            presentation_time = MonotonicTimestampNs::new(
                presentation_time
                    .get()
                    .checked_add(intervals.checked_mul(refresh_ns)?)?,
            );
        }
        Some(PrimaryRefreshClaim {
            sequence,
            presentation_time,
            clock_generation: frontier.clock_generation,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn make_target(
        &mut self,
        sequence: u64,
        presentation_time: MonotonicTimestampNs,
        predicted_total_cost: Duration,
        reason: PresentationTargetReason,
        estimated: bool,
        predicted_unreachable: bool,
        submit_not_before: MonotonicTimestampNs,
    ) -> PresentationTarget {
        let target = PresentationTarget {
            sequence,
            presentation_time,
            submit_not_before,
            render_start_deadline: presentation_time.saturating_sub_duration(predicted_total_cost),
            refresh_interval: self.refresh_interval,
            reason,
            clock_generation: self.clock_generation,
            estimated,
            predicted_unreachable,
            physical_claim: PrimaryRefreshClaim {
                sequence,
                presentation_time,
                clock_generation: self.clock_generation,
            },
            selection_evidence: TargetSelectionEvidence {
                earliest_feasible_sequence: sequence,
                binding: reason != PresentationTargetReason::ReactiveDouble,
            },
        };
        if self
            .last_abandoned_target_identity
            .is_some_and(|identity| identity == target.physical_claim().identity())
        {
            // Reusing an abandoned physical opportunity would make target
            // identity churn observable as a silent reservation mutation.
            // The planner's claim-aware ordering should make this impossible.
            self.target_identity_reuse_after_abandonment = self
                .target_identity_reuse_after_abandonment
                .saturating_add(1);
        }
        self.last_abandoned_target_identity = None;
        target
    }
}

const SUBMIT_NOT_BEFORE_GUARD: Duration = Duration::from_micros(100);

fn submit_not_before(
    presentation_time: MonotonicTimestampNs,
    refresh_interval: Duration,
) -> MonotonicTimestampNs {
    presentation_time
        .saturating_sub_duration(refresh_interval)
        .checked_add(SUBMIT_NOT_BEFORE_GUARD)
        .unwrap_or(presentation_time)
}

fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn claim_is_strictly_later(candidate: PrimaryRefreshClaim, frontier: PrimaryRefreshClaim) -> bool {
    candidate.sequence > frontier.sequence
        && candidate.presentation_time > frontier.presentation_time
        && candidate.clock_generation == frontier.clock_generation
}

fn claim_is_strictly_earlier(
    candidate: PrimaryRefreshClaim,
    upper_bound: PrimaryRefreshClaim,
) -> bool {
    candidate.sequence < upper_bound.sequence
        && candidate.presentation_time < upper_bound.presentation_time
        && candidate.clock_generation == upper_bound.clock_generation
}

fn nonzero_refresh(refresh_interval: Duration) -> Duration {
    if refresh_interval.is_zero() {
        Duration::from_nanos(1)
    } else {
        refresh_interval
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const REFRESH_NS: u64 = 10_000_000;

    #[test]
    fn pending_frame_targets_exactly_the_following_sequence() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        assert_eq!(
            planner.note_presented(MonotonicTimestampNs::new(70_000_000)),
            1
        );
        let pending = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        let ready = planner
            .plan_render_ahead(
                pending,
                MonotonicTimestampNs::new(72_000_000),
                Duration::from_millis(2),
                PresentationTargetReason::PredictedPressure,
            )
            .unwrap();

        assert_eq!(ready.sequence(), pending.sequence() + 1);
        assert!(!ready.predicted_unreachable());
    }

    #[test]
    fn predicted_pressure_keeps_an_unreachable_immediate_successor_armed() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let pending = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        let now = MonotonicTimestampNs::new(78_000_001);
        let first = planner
            .plan_render_ahead(
                pending,
                now,
                Duration::from_millis(12),
                PresentationTargetReason::PredictedPressure,
            )
            .expect("predicted pressure must still arm the physical successor");
        let repeated = planner
            .plan_render_ahead(
                pending,
                now,
                Duration::from_millis(12),
                PresentationTargetReason::PredictedPressure,
            )
            .expect("repeated evaluation preserves the armed successor");

        assert_eq!(first.sequence, pending.sequence + 1);
        assert_eq!(first.presentation_time.get(), 90_000_000);
        assert!(first.predicted_unreachable);
        assert_eq!(first.selection_evidence.earliest_feasible_sequence, 4);
        assert_eq!(repeated, first);
        assert_eq!(planner.scheduled_target(), Some(first));
    }

    #[test]
    fn proven_miss_attempts_only_pending_plus_one_when_unreachable() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let pending = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();
        let recovery = planner
            .plan_render_ahead(
                pending,
                MonotonicTimestampNs::new(78_000_001),
                Duration::from_millis(12),
                PresentationTargetReason::ProvenReadinessMiss,
            )
            .unwrap();

        assert_eq!(recovery.sequence(), pending.sequence() + 1);
        assert!(recovery.predicted_unreachable());
    }

    #[test]
    fn changed_estimate_only_moves_an_armed_deadline_earlier() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let original = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        let earlier = planner.reschedule_earlier(original, Duration::from_millis(4));
        let not_later = planner.reschedule_earlier(earlier, Duration::from_millis(1));

        assert_eq!(earlier.identity(), original.identity());
        assert!(earlier.render_start_deadline() < original.render_start_deadline());
        assert_eq!(
            not_later.render_start_deadline(),
            earlier.render_start_deadline()
        );
    }

    #[test]
    fn clock_generation_change_invalidates_old_targets() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        let target = planner
            .plan_normal(MonotonicTimestampNs::new(1), Duration::from_millis(2))
            .unwrap();

        planner.invalidate(Duration::from_nanos(REFRESH_NS));

        assert!(!planner.is_current(target));
        assert_eq!(planner.pre_render_abandoned(), 1);
    }

    #[test]
    fn presented_successor_terminates_unstarted_scheduled_target() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        planner
            .plan_normal(MonotonicTimestampNs::new(1), Duration::from_millis(2))
            .unwrap();

        planner.note_presented(MonotonicTimestampNs::new(10_000_000));

        assert_eq!(planner.scheduled_target(), None);
        assert_eq!(planner.pre_render_abandoned(), 1);
    }

    #[test]
    fn overtaken_target_is_abandoned_before_a_new_successor_is_allocated() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let original = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        assert_eq!(planner.abandon_scheduled_target(), Some(original));
        let replacement = planner
            .plan_successor_after(
                PresentationTarget {
                    sequence: original.sequence + 1,
                    presentation_time: MonotonicTimestampNs::new(90_000_000),
                    ..original
                },
                MonotonicTimestampNs::new(95_000_000),
                Duration::from_millis(2),
                PresentationTargetReason::PredictedPressure,
            )
            .unwrap();

        assert_ne!(replacement.identity(), original.identity());
        assert_eq!(planner.pre_render_abandoned(), 1);
        assert_eq!(planner.scheduled_target(), Some(replacement));
    }

    #[test]
    fn reusing_an_abandoned_physical_claim_is_counted() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let original = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        assert_eq!(planner.abandon_scheduled_target(), Some(original));
        let replacement = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        assert_eq!(replacement.physical_claim(), original.physical_claim());
        assert_eq!(planner.target_identity_reuse_after_abandonment(), 1);
    }

    #[test]
    fn presented_sequence_is_derived_from_timestamp_intervals() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(6_060_606));

        assert_eq!(
            planner.note_presented(MonotonicTimestampNs::new(6_060_606)),
            1
        );
        assert_eq!(
            planner.note_presented(MonotonicTimestampNs::new(18_181_818)),
            3
        );
        assert_eq!(
            planner.note_presented(MonotonicTimestampNs::new(36_363_636)),
            6
        );
    }

    #[test]
    fn completion_stamped_with_the_recorded_vblank_does_not_add_a_refresh() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(6_060_606));
        assert_eq!(
            planner.note_presented(MonotonicTimestampNs::new(6_060_606)),
            1
        );
        // A cursor-only completion carrying the same vblank timestamp.
        assert_eq!(
            planner.note_presented(MonotonicTimestampNs::new(6_060_606)),
            1
        );
        // The next primary one refresh later is sequence 2, not 3.
        assert_eq!(
            planner.note_presented(MonotonicTimestampNs::new(12_121_212)),
            2
        );
    }

    #[test]
    fn variable_presentation_advances_once_after_a_9_4_ms_165_hz_interval() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(6_060_606));
        planner.note_presented(MonotonicTimestampNs::new(1_000_000_000));
        let presented_at = MonotonicTimestampNs::new(1_009_400_000);

        let prepared = planner
            .prepare_variable_presented(presented_at)
            .expect("actual variable pageflip can be accounted");

        assert_eq!(prepared.logical_sequence(), 2);
        assert_eq!(prepared.claim().presentation_time, presented_at);
        assert_eq!(prepared.claim().clock_generation, 1);
        assert_eq!(planner.commit_presented(prepared), 2);
    }

    #[test]
    fn variable_presentation_after_100_ms_idle_advances_once() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(6_060_606));
        planner.note_presented(MonotonicTimestampNs::new(1_000_000_000));
        let presented_at = MonotonicTimestampNs::new(1_100_000_000);

        let prepared = planner
            .prepare_variable_presented(presented_at)
            .expect("actual variable pageflip can be accounted after idle");

        assert_eq!(prepared.logical_sequence(), 2);
        assert_eq!(prepared.claim().presentation_time, presented_at);
        assert_eq!(planner.commit_presented(prepared), 2);
    }

    #[test]
    fn variable_sequence_exhaustion_rejects_preparation_and_next_id() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(6_060_606));
        planner.last_presented_sequence = u64::MAX;

        assert!(
            planner
                .prepare_variable_presented(MonotonicTimestampNs::new(1_100_000_000))
                .is_none()
        );
        assert!(planner.next_variable_opportunity_id().is_none());
    }

    #[test]
    fn primary_claim_within_half_refresh_of_previous_primary_is_floored() {
        let refresh_ns = 6_060_606;
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(refresh_ns));
        let previous = planner.prepare_presented(MonotonicTimestampNs::new(1_000_000_000));
        planner.commit_presented(previous);
        let previous = previous.claim();

        // A late receive-based estimate followed by an accurate one lands
        // less than half a refresh after the previous primary anchor.
        let estimated = planner.prepare_presented(MonotonicTimestampNs::new(1_002_000_000));
        assert_eq!(estimated.logical_sequence(), previous.sequence);

        let floored = estimated
            .strictly_after_primary(previous)
            .expect("same-sequence claim is floored");
        assert_eq!(floored.logical_sequence(), previous.sequence + 1);
        assert_eq!(
            floored.claim().presentation_time,
            MonotonicTimestampNs::new(1_002_000_000)
        );

        let backwards = planner.prepare_presented(MonotonicTimestampNs::new(999_000_000));
        let floored = backwards
            .strictly_after_primary(previous)
            .expect("backwards claim is floored");
        assert_eq!(floored.logical_sequence(), previous.sequence + 1);
        assert_eq!(
            floored.claim().presentation_time,
            MonotonicTimestampNs::new(1_000_000_001)
        );
    }

    #[test]
    fn strictly_later_or_foreign_generation_primary_claims_are_not_floored() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(6_060_606));
        let previous = planner.prepare_presented(MonotonicTimestampNs::new(1_000_000_000));
        planner.commit_presented(previous);
        let previous = previous.claim();

        let next = planner.prepare_presented(MonotonicTimestampNs::new(1_006_060_606));
        assert!(next.strictly_after_primary(previous).is_none());

        let foreign = PrimaryRefreshClaim {
            clock_generation: previous.clock_generation + 1,
            ..previous
        };
        let same = planner.prepare_presented(MonotonicTimestampNs::new(1_000_000_000));
        assert!(same.strictly_after_primary(foreign).is_none());
    }

    #[test]
    fn conservative_anchor_never_falls_behind_the_recorded_primary_claim() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(6_060_606));
        planner.last_presented_sequence = 42;
        planner.last_presented_at = Some(MonotonicTimestampNs::new(1_000_000_000));
        let recorded = planner
            .prepare_variable_presented(MonotonicTimestampNs::new(1_002_000_000))
            .expect("variable claim")
            .claim();
        assert_eq!(recorded.sequence, 43);

        let anchor = planner
            .prepare_presented(MonotonicTimestampNs::new(1_002_000_000))
            .no_earlier_than(recorded);
        assert_eq!(anchor.logical_sequence(), 43);
    }

    #[test]
    fn next_variable_opportunity_id_is_a_non_consuming_generation_scoped_successor() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(6_060_606));
        planner.clock_generation = 9;
        planner.last_presented_sequence = 42;
        let expected = crate::native::buffering::PresentationOpportunityId::new(9, 43);

        assert_eq!(planner.next_variable_opportunity_id(), Some(expected));
        assert_eq!(planner.next_variable_opportunity_id(), Some(expected));
        assert_eq!(planner.last_presented_sequence, 42);
    }

    #[test]
    fn variable_opportunity_identity_ignores_elapsed_time_and_refresh_interval() {
        let expected = crate::native::buffering::PresentationOpportunityId::new(1, 43);
        let last_presented_at_ns = 1_000_000_000;

        for refresh_interval_ns in [6_060_606, 9_400_000, 16_666_667] {
            for elapsed_ns in [6_100_000, 9_400_000, 100_000_000] {
                let mut planner =
                    PresentationDeadlinePlanner::new(Duration::from_nanos(refresh_interval_ns));
                planner.last_presented_sequence = 42;
                planner.last_presented_at = Some(MonotonicTimestampNs::new(last_presented_at_ns));
                let next_present = MonotonicTimestampNs::new(last_presented_at_ns + elapsed_ns);

                let prepared = planner
                    .prepare_variable_presented(next_present)
                    .expect("variable physical presentation has a next sequence");

                assert_eq!(prepared.claim().opportunity_id(), expected);
                assert_eq!(planner.next_variable_opportunity_id(), Some(expected));
            }
        }
    }

    #[test]
    fn prepared_presentation_is_side_effect_free_until_commit() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(10_000_000));
        planner.note_presented(MonotonicTimestampNs::new(100_000_000));
        let scheduled = planner
            .plan_normal(
                MonotonicTimestampNs::new(101_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        let prepared = planner.prepare_presented(MonotonicTimestampNs::new(110_000_000));

        assert_eq!(prepared.logical_sequence(), 2);
        assert_eq!(planner.scheduled_target(), Some(scheduled));
        assert_eq!(planner.pre_render_abandoned(), 0);
    }

    #[test]
    fn committing_prepared_presentation_abandons_the_old_schedule_once() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(10_000_000));
        planner.note_presented(MonotonicTimestampNs::new(100_000_000));
        planner.plan_normal(
            MonotonicTimestampNs::new(101_000_000),
            Duration::from_millis(2),
        );

        let prepared = planner.prepare_presented(MonotonicTimestampNs::new(110_000_000));

        assert_eq!(planner.commit_presented(prepared), 2);
        assert_eq!(planner.scheduled_target(), None);
        assert_eq!(planner.pre_render_abandoned(), 1);
    }

    #[test]
    fn normal_target_submission_boundary_is_immediate_for_n_plus_one_only() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));

        let next = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();
        assert_eq!(next.sequence, 2);
        assert!(next.submit_not_before().get() < 71_000_000);

        let later = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(12),
            )
            .unwrap();
        assert_eq!(later.sequence, 3);
        assert!(later.submit_not_before().get() > 71_000_000);
        assert_eq!(later.submit_not_before().get(), 80_100_000);
    }

    #[test]
    fn ready_frame_can_pull_n_plus_two_into_a_reachable_n_plus_one() {
        let refresh = Duration::from_nanos(6_060_606);
        let mut planner = PresentationDeadlinePlanner::new(refresh);
        let presented_at = MonotonicTimestampNs::new(1_000_000_000);
        planner.note_presented(presented_at);
        let old_target = planner
            .plan_normal(
                MonotonicTimestampNs::new(1_001_000_000),
                Duration::from_nanos(5_807_000),
            )
            .expect("conservative pre-render target");
        assert_eq!(old_target.sequence, 3);
        assert_eq!(old_target.submit_not_before().get(), 1_006_160_606);

        let pull_in = planner
            .ready_target_pull_in(
                MonotonicTimestampNs::new(1_005_500_000),
                ReadyPresentationServiceEstimate::new(300_000, 190_000),
                PrimaryRefreshClaim {
                    sequence: 1,
                    presentation_time: presented_at,
                    clock_generation: 1,
                },
                old_target,
            )
            .expect("N+1 remains reachable after render completion");

        assert_eq!(pull_in.abandoned_target(), old_target);
        assert_eq!(pull_in.replacement_target().sequence, 2);
        assert_eq!(
            pull_in.replacement_target().presentation_time.get(),
            1_006_060_606
        );
        assert_eq!(
            pull_in.replacement_target().submit_not_before().get(),
            1_005_500_000
        );
    }

    #[test]
    fn ready_target_pull_in_rejects_late_or_owned_opportunities() {
        let refresh = Duration::from_nanos(6_060_606);
        let mut planner = PresentationDeadlinePlanner::new(refresh);
        let presented_at = MonotonicTimestampNs::new(1_000_000_000);
        planner.note_presented(presented_at);
        let old_target = planner
            .plan_normal(
                MonotonicTimestampNs::new(1_001_000_000),
                Duration::from_nanos(5_807_000),
            )
            .expect("conservative pre-render target");
        let service = ReadyPresentationServiceEstimate::new(300_000, 190_000);
        let frontier = PrimaryRefreshClaim {
            sequence: 1,
            presentation_time: presented_at,
            clock_generation: 1,
        };

        assert!(
            planner
                .ready_target_pull_in(
                    MonotonicTimestampNs::new(1_006_000_000),
                    service,
                    frontier,
                    old_target,
                )
                .is_none()
        );

        let owned_frontier = frontier.successor(refresh).expect("N+1 claim");
        assert!(
            planner
                .ready_target_pull_in(
                    MonotonicTimestampNs::new(1_005_500_000),
                    service,
                    owned_frontier,
                    old_target,
                )
                .is_none()
        );

        let advisory = PresentationTarget {
            reason: PresentationTargetReason::ReactiveDouble,
            ..old_target
        };
        assert!(
            planner
                .ready_target_pull_in(
                    MonotonicTimestampNs::new(1_005_500_000),
                    service,
                    frontier,
                    advisory,
                )
                .is_none()
        );
    }

    #[test]
    fn reactive_target_is_non_gating_reachable_metadata() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        assert_eq!(
            planner.note_presented(MonotonicTimestampNs::new(70_000_000)),
            1
        );

        let target = planner
            .reactive_target(
                MonotonicTimestampNs::new(75_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        assert_eq!(target.sequence, 2);
        assert_eq!(target.presentation_time.get(), 80_000_000);
        assert_eq!(target.render_start_deadline.get(), 75_000_000);
        assert_eq!(target.submit_not_before().get(), 75_000_000);
        assert_eq!(target.reason, PresentationTargetReason::ReactiveDouble);
        assert_eq!(target.authority(), PresentationTargetAuthority::Advisory);
        assert!(!target.is_binding());
        assert_eq!(planner.scheduled_target(), None);
    }

    #[test]
    fn pessimistic_reactive_prediction_keeps_the_next_cadence_and_reports_risk() {
        let refresh = Duration::from_nanos(6_060_606);
        let mut planner = PresentationDeadlinePlanner::new(refresh);
        let presented_at = MonotonicTimestampNs::new(1_000_000_000);
        planner.note_presented(presented_at);
        let now = MonotonicTimestampNs::new(1_000_500_000);
        let advisory = planner
            .reactive_target(now, Duration::from_millis(17))
            .unwrap();

        assert_eq!(advisory.sequence, 2);
        assert_eq!(
            advisory.presentation_time.get(),
            presented_at.get() + refresh.as_nanos() as u64
        );
        assert_eq!(advisory.authority(), PresentationTargetAuthority::Advisory);
        assert!(advisory.predicted_unreachable);
        assert_eq!(advisory.render_start_deadline, now);
        assert_eq!(advisory.submit_not_before(), now);
        assert_eq!(advisory.physical_claim.sequence, advisory.sequence);
        assert_eq!(
            advisory.physical_claim.presentation_time,
            advisory.presentation_time
        );
        assert_eq!(
            planner.primary_refresh_frontier(advisory),
            Some(PrimaryRefreshFrontier {
                sequence: advisory.sequence,
                presentation_time: advisory.presentation_time,
                clock_generation: 1,
            })
        );
        assert_eq!(
            advisory.selection_evidence(),
            TargetSelectionEvidence {
                earliest_feasible_sequence: 4,
                binding: false,
            }
        );
    }

    #[test]
    fn reactive_target_selects_a_strictly_future_refresh_at_an_exact_boundary() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));

        let target = planner
            .reactive_target(MonotonicTimestampNs::new(80_000_000), Duration::ZERO)
            .unwrap();

        assert_eq!(target.sequence, 3);
        assert_eq!(target.presentation_time.get(), 90_000_000);
    }

    #[test]
    fn reactive_target_skips_elapsed_opportunities_but_not_for_prediction() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(REFRESH_NS));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));

        let target = planner
            .reactive_target(
                MonotonicTimestampNs::new(95_000_000),
                Duration::from_millis(20),
            )
            .unwrap();

        assert_eq!(target.sequence, 4);
        assert_eq!(target.presentation_time.get(), 100_000_000);
        assert!(target.predicted_unreachable);
        assert_eq!(target.selection_evidence.earliest_feasible_sequence, 6);
        assert_eq!(target.physical_claim.sequence, target.sequence);
        assert_eq!(
            target.physical_claim.presentation_time,
            target.presentation_time
        );
        assert_eq!(
            planner.primary_refresh_frontier(target),
            Some(target.physical_claim)
        );
        assert_eq!(target.submit_not_before().get(), 95_000_000);
        assert_eq!(target.render_start_deadline.get(), 95_000_000);
        assert_eq!(planner.scheduled_target(), None);
    }

    #[test]
    fn reactive_target_after_preserves_strict_order_with_a_future_target() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(10_000_000));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let lower_bound = planner
            .reactive_target(
                MonotonicTimestampNs::new(75_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        let target = planner
            .reactive_target_after(
                MonotonicTimestampNs::new(75_000_000),
                Duration::from_millis(2),
                lower_bound,
            )
            .unwrap();

        assert_eq!(target.sequence, 3);
        assert_eq!(target.presentation_time.get(), 90_000_000);
        assert_eq!(target.render_start_deadline.get(), 75_000_000);
        assert_eq!(target.submit_not_before().get(), 75_000_000);
    }

    #[test]
    fn reactive_target_after_uses_prediction_as_evidence_not_ordering() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(10_000_000));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let lower_bound = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        let target = planner
            .reactive_target_after(
                MonotonicTimestampNs::new(72_000_000),
                Duration::from_millis(50),
                lower_bound,
            )
            .unwrap();

        assert_eq!(target.sequence, lower_bound.sequence + 1);
        assert_eq!(target.presentation_time.get(), 90_000_000);
        assert!(target.predicted_unreachable);
        assert_eq!(target.selection_evidence.earliest_feasible_sequence, 7);
        assert_eq!(target.physical_claim.sequence, target.sequence);
        assert_eq!(
            target.physical_claim.presentation_time,
            target.presentation_time
        );
    }

    #[test]
    fn reactive_target_after_skips_elapsed_refreshes_only() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(10_000_000));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let lower_bound = planner
            .reactive_target(
                MonotonicTimestampNs::new(75_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        let target = planner
            .reactive_target_after(
                MonotonicTimestampNs::new(95_000_000),
                Duration::from_millis(20),
                lower_bound,
            )
            .unwrap();

        assert_eq!(target.sequence, 4);
        assert_eq!(target.presentation_time.get(), 100_000_000);
        assert!(target.predicted_unreachable);
        assert_eq!(target.selection_evidence.earliest_feasible_sequence, 6);
    }

    #[test]
    fn reactive_target_after_orders_strictly_after_an_advisory_cadence_target() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(10_000_000));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let now = MonotonicTimestampNs::new(95_000_000);
        let advisory = planner
            .reactive_target(now, Duration::from_millis(20))
            .unwrap();
        assert_eq!(advisory.sequence, 4);

        let target = planner
            .reactive_target_after(now, Duration::from_millis(20), advisory)
            .unwrap();

        assert_eq!(target.sequence, advisory.sequence + 1);
        assert_eq!(target.presentation_time.get(), 110_000_000);
        assert!(target.predicted_unreachable);
        assert_eq!(target.selection_evidence.earliest_feasible_sequence, 6);
        assert_eq!(target.physical_claim.sequence, target.sequence);
        assert_eq!(
            target.physical_claim.presentation_time,
            target.presentation_time
        );
    }

    #[test]
    fn successor_after_keeps_the_first_future_refresh_after_its_lower_bound() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(10_000_000));
        planner.note_presented(MonotonicTimestampNs::new(70_000_000));
        let lower_bound = planner
            .plan_normal(
                MonotonicTimestampNs::new(71_000_000),
                Duration::from_millis(2),
            )
            .unwrap();

        let target = planner
            .plan_successor_after(
                lower_bound,
                MonotonicTimestampNs::new(72_000_000),
                Duration::from_millis(20),
                PresentationTargetReason::PredictedPressure,
            )
            .unwrap();

        assert_eq!(target.sequence, lower_bound.sequence + 1);
        assert_eq!(target.presentation_time.get(), 90_000_000);
        assert!(target.predicted_unreachable);
        assert_eq!(target.selection_evidence.earliest_feasible_sequence, 4);
    }

    #[test]
    fn one_thousand_reactive_frames_never_intentionally_target_n_plus_two() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(6_060_606));
        let mut presented_at = MonotonicTimestampNs::new(0);
        for expected_sequence in 1..=1_000 {
            let target = planner
                .reactive_target(presented_at, Duration::ZERO)
                .unwrap();
            assert_eq!(target.sequence, expected_sequence);
            assert_eq!(target.reason, PresentationTargetReason::ReactiveDouble);
            assert_eq!(planner.scheduled_target(), None);
            presented_at = target.presentation_time;
            assert_eq!(planner.note_presented(presented_at), expected_sequence);
        }
    }

    #[test]
    fn pessimistic_reactive_prediction_preserves_one_refresh_cadence_for_one_thousand_frames() {
        let refresh = Duration::from_nanos(6_060_606);
        let mut planner = PresentationDeadlinePlanner::new(refresh);
        let mut presented_at = MonotonicTimestampNs::new(1_000_000_000);
        assert_eq!(planner.note_presented(presented_at), 1);

        for expected_sequence in 2..=1_001 {
            let target = planner
                .reactive_target(presented_at, Duration::from_millis(17))
                .unwrap();
            assert_eq!(target.sequence, expected_sequence);
            assert!(target.predicted_unreachable);
            assert!(target.selection_evidence.earliest_feasible_sequence > target.sequence);
            presented_at = target.presentation_time;
            assert_eq!(planner.note_presented(presented_at), expected_sequence);
        }
    }

    #[test]
    fn commit_timing_chooses_first_refresh_not_before_requested_target() {
        for refresh in [60, 120, 165] {
            let interval = Duration::from_nanos(1_000_000_000 / refresh);
            let mut planner = PresentationDeadlinePlanner::new(interval);
            planner.note_presented(MonotonicTimestampNs::new(1_000_000_000));
            let requested =
                MonotonicTimestampNs::new(1_000_000_000 + interval.as_nanos() as u64 + 1);
            let target = planner
                .plan_not_before(
                    MonotonicTimestampNs::new(1_000_000_000 + 1_000),
                    requested,
                    Duration::from_micros(500),
                )
                .unwrap();
            assert!(target.presentation_time.get() >= requested.get());
            assert_eq!(target.reason, PresentationTargetReason::CommitTiming);
        }
    }

    #[test]
    fn fixed_grid_targets_are_stable_at_common_refresh_rates() {
        const PRESENTED_AT_NS: u64 = 1_000_000_000;
        const NOW_NS: u64 = PRESENTED_AT_NS + 100_000;
        const PREDICTED_COST: Duration = Duration::from_nanos(200_000);

        for interval_ns in [16_666_667, 8_333_333, 6_944_444, 6_060_606] {
            let interval = Duration::from_nanos(interval_ns);
            let first_target_ns = PRESENTED_AT_NS + interval_ns;
            let second_target_ns = PRESENTED_AT_NS + 2 * interval_ns;

            let mut normal_planner = PresentationDeadlinePlanner::new(interval);
            normal_planner.note_presented(MonotonicTimestampNs::new(PRESENTED_AT_NS));
            let normal = normal_planner
                .plan_normal(MonotonicTimestampNs::new(NOW_NS), PREDICTED_COST)
                .unwrap();
            assert_eq!(normal.sequence(), 2);
            assert_eq!(normal.presentation_time.get(), first_target_ns);
            assert_eq!(normal.refresh_interval, interval);

            let mut commit_planner = PresentationDeadlinePlanner::new(interval);
            commit_planner.note_presented(MonotonicTimestampNs::new(PRESENTED_AT_NS));
            let commit = commit_planner
                .plan_not_before(
                    MonotonicTimestampNs::new(NOW_NS),
                    MonotonicTimestampNs::new(first_target_ns + 1),
                    PREDICTED_COST,
                )
                .unwrap();
            assert_eq!(commit.sequence(), 3);
            assert_eq!(commit.presentation_time.get(), second_target_ns);
            assert_eq!(commit.refresh_interval, interval);
            assert_eq!(commit.reason, PresentationTargetReason::CommitTiming);

            let reactive_planner = {
                let mut planner = PresentationDeadlinePlanner::new(interval);
                planner.note_presented(MonotonicTimestampNs::new(PRESENTED_AT_NS));
                planner
            };
            let reactive = reactive_planner
                .reactive_target(MonotonicTimestampNs::new(NOW_NS), PREDICTED_COST)
                .unwrap();
            assert_eq!(reactive.sequence(), 2);
            assert_eq!(reactive.presentation_time.get(), first_target_ns);
            assert_eq!(reactive.refresh_interval, interval);
            assert_eq!(reactive.reason, PresentationTargetReason::ReactiveDouble);

            let mut successor_planner = PresentationDeadlinePlanner::new(interval);
            successor_planner.note_presented(MonotonicTimestampNs::new(PRESENTED_AT_NS));
            let pending = successor_planner
                .plan_normal(MonotonicTimestampNs::new(NOW_NS), PREDICTED_COST)
                .unwrap();
            let successor = successor_planner
                .plan_successor_after(
                    pending,
                    MonotonicTimestampNs::new(NOW_NS),
                    PREDICTED_COST,
                    PresentationTargetReason::Normal,
                )
                .unwrap();
            assert_eq!(successor.sequence(), 3);
            assert_eq!(successor.presentation_time.get(), second_target_ns);
            assert_eq!(successor.refresh_interval, interval);
        }
    }

    #[test]
    fn presentation_timing_target_conversions_stay_fixed_vsync() {
        let interval = Duration::from_nanos(6_944_444);
        let target = PresentationTarget {
            sequence: 9,
            presentation_time: MonotonicTimestampNs::new(1_062_500_000),
            submit_not_before: MonotonicTimestampNs::new(1_050_000_000),
            render_start_deadline: MonotonicTimestampNs::new(1_040_000_000),
            refresh_interval: interval,
            reason: PresentationTargetReason::Normal,
            clock_generation: 4,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: PrimaryRefreshClaim {
                sequence: 8,
                presentation_time: MonotonicTimestampNs::new(1_055_555_556),
                clock_generation: 4,
            },
            selection_evidence: TargetSelectionEvidence::default(),
        };

        let logical = target.opportunity();
        assert_eq!(
            logical.id(),
            crate::native::buffering::PresentationOpportunityId::new(4, 9)
        );
        assert_eq!(
            logical.timing(),
            crate::native::presentation_timing::PresentationTiming::FixedVsync {
                target_time: target.presentation_time,
                refresh_interval: interval,
            }
        );

        let physical = target.physical_opportunity();
        assert_eq!(
            physical.id(),
            crate::native::buffering::PresentationOpportunityId::new(4, 8)
        );
        assert_eq!(
            physical.timing(),
            crate::native::presentation_timing::PresentationTiming::FixedVsync {
                target_time: target.physical_claim.presentation_time,
                refresh_interval: interval,
            }
        );
    }

    #[test]
    fn commit_timing_accounts_for_render_cost_without_presenting_early() {
        let interval = Duration::from_millis(10);
        let mut planner = PresentationDeadlinePlanner::new(interval);
        planner.note_presented(MonotonicTimestampNs::new(100_000_000));
        let target = planner
            .plan_not_before(
                MonotonicTimestampNs::new(101_000_000),
                MonotonicTimestampNs::new(105_000_000),
                Duration::from_millis(7),
            )
            .unwrap();

        assert_eq!(target.presentation_time.get(), 110_000_000);
        assert!(target.render_start_deadline().get() <= 103_000_000);
    }

    #[test]
    fn commit_timing_past_target_is_immediately_render_eligible() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_millis(10));
        planner.note_presented(MonotonicTimestampNs::new(100_000_000));
        let target = planner
            .plan_not_before(
                MonotonicTimestampNs::new(121_000_000),
                MonotonicTimestampNs::new(90_000_000),
                Duration::from_millis(1),
            )
            .unwrap();
        assert_eq!(target.presentation_time.get(), 130_000_000);
    }

    #[test]
    fn commit_timing_target_is_invalidated_with_the_clock_generation() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_millis(10));
        let target = planner
            .plan_not_before(
                MonotonicTimestampNs::new(1),
                MonotonicTimestampNs::new(2),
                Duration::from_nanos(1),
            )
            .unwrap();
        planner.invalidate(Duration::from_millis(10));
        assert!(!planner.is_current(target));
    }

    #[test]
    fn commit_timing_handles_large_timestamp_without_overflow() {
        let mut planner = PresentationDeadlinePlanner::new(Duration::from_nanos(1));
        planner.note_presented(MonotonicTimestampNs::new(u64::MAX - 100));
        let target = planner
            .plan_not_before(
                MonotonicTimestampNs::new(u64::MAX - 10),
                MonotonicTimestampNs::new(u64::MAX - 5),
                Duration::from_nanos(1),
            )
            .unwrap();
        assert!(target.presentation_time.get() >= u64::MAX - 5);
    }
}
