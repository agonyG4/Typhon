use std::time::Duration;

use super::*;

/// The timestamp carried by one `wl_surface.commit`.  It remains in the
/// advertised presentation-clock domain until the native scheduler asks for
/// a monotonic wake-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitTimingConstraint {
    pub seconds: u64,
    pub nanoseconds: u32,
}

impl CommitTimingConstraint {
    pub(in crate::compositor) fn from_protocol(seconds: u64, nanoseconds: u32) -> Option<Self> {
        if nanoseconds >= 1_000_000_000 {
            None
        } else {
            Some(Self {
                seconds,
                nanoseconds,
            })
        }
    }

    #[cfg(test)]
    pub(in crate::compositor) const fn seconds(self) -> u64 {
        self.seconds
    }

    pub(in crate::compositor) const fn ordering_key(self) -> (u64, u32) {
        (self.seconds, self.nanoseconds)
    }

    pub const fn protocol_seconds(self) -> (u32, u32) {
        ((self.seconds >> 32) as u32, self.seconds as u32)
    }

    pub const fn nanoseconds(self) -> u32 {
        self.nanoseconds
    }

    pub(in crate::compositor) fn as_nanos(self) -> Option<u128> {
        Some(
            u128::from(self.seconds)
                .saturating_mul(1_000_000_000)
                .saturating_add(u128::from(self.nanoseconds)),
        )
    }

    pub(in crate::compositor) fn is_due(self, clock: PresentationClock) -> bool {
        PresentationTimestamp::from_clock(clock)
            .ok()
            .is_some_and(|now| self.is_due_at(now))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::compositor) struct PendingSurfacePacingState {
    pub(in crate::compositor) fifo_set_barrier: bool,
    pub(in crate::compositor) fifo_wait_barrier: bool,
    pub(in crate::compositor) commit_timing: Option<CommitTimingConstraint>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::compositor) struct CapturedSurfacePacing {
    pub(in crate::compositor) fifo_set_barrier: bool,
    pub(in crate::compositor) fifo_wait_barrier: bool,
    pub(in crate::compositor) fifo_wait_ignored_for_synchronized_subsurface: bool,
    pub(in crate::compositor) commit_timing: Option<CommitTimingConstraint>,
    pub(in crate::compositor) commit_timing_readiness: Option<CommitTimingReadiness>,
}

impl CapturedSurfacePacing {
    pub(in crate::compositor) const fn from_pending(pending: PendingSurfacePacingState) -> Self {
        Self {
            fifo_set_barrier: pending.fifo_set_barrier,
            fifo_wait_barrier: pending.fifo_wait_barrier,
            fifo_wait_ignored_for_synchronized_subsurface: false,
            commit_timing: pending.commit_timing,
            commit_timing_readiness: None,
        }
    }

    pub(in crate::compositor) const fn is_boundary(self) -> bool {
        self.fifo_set_barrier
            || (self.fifo_wait_barrier && !self.fifo_wait_ignored_for_synchronized_subsurface)
            || self.commit_timing.is_some()
    }
}

fn fifo_wait_blocks(pacing: CapturedSurfacePacing, barrier_active: bool) -> bool {
    pacing.fifo_wait_barrier
        && !pacing.fifo_wait_ignored_for_synchronized_subsurface
        && barrier_active
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::compositor) struct FifoBarrierGeneration(u64);

impl FifoBarrierGeneration {
    pub(in crate::compositor) const fn new(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum FifoBarrierClearReason {
    Presented,
    ForwardProgressFallback,
    SurfaceTeardown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) struct FifoBarrierClaim {
    pub(in crate::compositor) surface_id: u32,
    pub(in crate::compositor) surface_generation: u64,
    pub(in crate::compositor) fifo_barrier_generation: FifoBarrierGeneration,
    pub(in crate::compositor) commit_sequence: SurfaceCommitSequence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) struct ActiveFifoBarrier {
    pub(in crate::compositor) surface_generation: u64,
    pub(in crate::compositor) fifo_barrier_generation: FifoBarrierGeneration,
    pub(in crate::compositor) commit_sequence: SurfaceCommitSequence,
    pub(in crate::compositor) fallback_deadline_ns: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SurfacePacingMetrics {
    pub barriers_captured: u64,
    pub barriers_activated: u64,
    pub waits_captured: u64,
    pub waits_blocked: u64,
    pub waits_ignored_for_synchronized_subsurfaces: u64,
    pub barriers_cleared_by_presentation: u64,
    pub barriers_cleared_by_fallback: u64,
    pub stale_barrier_clear_attempts: u64,
    pub pacing_protected_transactions: u64,
    pub timestamps_accepted: u64,
    pub past_targets: u64,
    pub future_targets: u64,
    pub timing_protocol_errors: u64,
    pub queue_resource_exhaustions: u64,
    pub transactions_blocked_by_timing: u64,
    pub released_for_predicted_target: u64,
    pub released_by_conservative_fallback: u64,
    pub early_presentation_violations: u64,
    pub realtime_plans_created: u64,
    pub realtime_mappings_revalidated: u64,
    pub realtime_backward_jump_replans: u64,
    pub realtime_forward_jump_already_due_releases: u64,
    pub stale_planner_transaction_ids: u64,
    pub equal_timestamp_independent_plans: u64,
    pub pre_submit_timing_deferrals: u64,
    pub queue_admission_resource_exhaustion: u64,
    pub commit_timing_candidates_planned: u64,
    pub commit_timing_candidates_already_armed: u64,
    pub commit_timing_multi_root_plans: u64,
    pub commit_timing_frame_claims_checked: u64,
    pub commit_timing_unsampled_targets_ignored_for_submit: u64,
    pub commit_timing_realtime_conservative_samples: u64,
    pub commit_timing_realtime_resample_deferrals: u64,
}

pub(in crate::compositor) const FIFO_FORWARD_PROGRESS_FALLBACK: Duration =
    Duration::from_millis(34);

pub(in crate::compositor) fn fifo_forward_progress_deadline(now_ns: u64, refresh_ns: u32) -> u64 {
    let refresh_ns = u64::from(refresh_ns.max(1));
    let refresh_aware = refresh_ns.saturating_mul(5).div_ceil(4);
    now_ns.saturating_add(refresh_aware.max(FIFO_FORWARD_PROGRESS_FALLBACK.as_nanos() as u64))
}

impl CompositorState {
    pub(in crate::compositor) fn note_surface_pacing_readiness_transition(&mut self) {
        self.surface_pacing_readiness_generation =
            advance_nonzero_serial(self.surface_pacing_readiness_generation);
    }

    pub(in crate::compositor) fn surface_pacing_readiness_pending(&self) -> bool {
        self.surface_pacing_readiness_generation != self.surface_pacing_serviced_generation
    }

    pub(in crate::compositor) const fn surface_pacing_readiness_generation(&self) -> u64 {
        self.surface_pacing_readiness_generation
    }

    pub(in crate::compositor) fn invalidate_surface_pacing_deadline_cache(&self) {
        self.surface_pacing_deadline_cache_valid.set(false);
    }

    #[cfg(test)]
    pub(in crate::compositor) fn surface_pacing_deadline_recomputations(&self) -> u64 {
        self.surface_pacing_deadline_recomputations.get()
    }

    pub(in crate::compositor) fn set_pending_fifo_barrier(&mut self, surface_id: u32) {
        if let Some(surface) = self.surface_resource_by_id(surface_id)
            && let Some(data) = surface.data::<SurfaceData>()
        {
            data.set_pending_fifo_barrier();
            self.surface_pacing_metrics.barriers_captured = self
                .surface_pacing_metrics
                .barriers_captured
                .saturating_add(1);
        }
    }

    pub(in crate::compositor) fn set_pending_fifo_wait(&mut self, surface_id: u32) {
        if let Some(surface) = self.surface_resource_by_id(surface_id)
            && let Some(data) = surface.data::<SurfaceData>()
        {
            data.set_pending_fifo_wait();
            self.surface_pacing_metrics.waits_captured =
                self.surface_pacing_metrics.waits_captured.saturating_add(1);
        }
    }

    pub(in crate::compositor) fn set_pending_commit_timing(
        &mut self,
        surface_id: u32,
        timestamp: CommitTimingConstraint,
    ) -> bool {
        let Some(surface) = self.surface_resource_by_id(surface_id) else {
            return false;
        };
        let Some(data) = surface.data::<SurfaceData>() else {
            return false;
        };
        if !data.set_pending_commit_timing(timestamp) {
            return false;
        }
        self.surface_pacing_metrics.timestamps_accepted = self
            .surface_pacing_metrics
            .timestamps_accepted
            .saturating_add(1);
        if timestamp.is_due(self.presentation_clock) {
            self.surface_pacing_metrics.past_targets =
                self.surface_pacing_metrics.past_targets.saturating_add(1);
        } else {
            self.surface_pacing_metrics.future_targets =
                self.surface_pacing_metrics.future_targets.saturating_add(1);
        }
        true
    }

    pub(in crate::compositor) fn remove_fifo_resource(
        &mut self,
        resource: &wp_fifo_v1::WpFifoV1,
        surface_id: u32,
    ) {
        if self
            .fifo_resources
            .get(&surface_id)
            .is_some_and(|existing| existing.id() == resource.id())
        {
            self.fifo_resources.remove(&surface_id);
        }
    }

    pub(in crate::compositor) fn remove_commit_timer_resource(
        &mut self,
        resource: &wp_commit_timer_v1::WpCommitTimerV1,
        surface_id: u32,
    ) {
        if self
            .commit_timer_resources
            .get(&surface_id)
            .is_some_and(|existing| existing.id() == resource.id())
        {
            self.commit_timer_resources.remove(&surface_id);
        }
    }

    pub(in crate::compositor) fn apply_captured_surface_pacing(
        &mut self,
        surface_id: u32,
        commit_sequence: SurfaceCommitSequence,
        pacing: CapturedSurfacePacing,
    ) {
        if pacing.is_boundary() {
            // The constraint is intentionally retained in the transaction,
            // but this metric records that it reached the ordered model.
            self.surface_pacing_metrics.pacing_protected_transactions = self
                .surface_pacing_metrics
                .pacing_protected_transactions
                .saturating_add(1);
        }
        let surface_generation = self
            .surface_presentation_generations
            .get(&surface_id)
            .copied()
            .unwrap_or_default();
        if !pacing.fifo_set_barrier {
            if let Some(readiness) = pacing.commit_timing_readiness {
                self.active_commit_timing_targets
                    .entry(surface_id)
                    .or_default()
                    .push((surface_generation, commit_sequence, readiness));
                self.trace_surface_pipeline_event(
                    SurfacePipelineEvent::CommitTimingCaptured,
                    surface_id,
                    commit_sequence,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                );
            }
            return;
        }
        self.next_fifo_barrier_generation = self
            .next_fifo_barrier_generation
            .checked_add(1)
            .unwrap_or(1);
        let generation = FifoBarrierGeneration::new(self.next_fifo_barrier_generation);
        let active = ActiveFifoBarrier {
            surface_generation,
            fifo_barrier_generation: generation,
            commit_sequence,
            fallback_deadline_ns: fifo_forward_progress_deadline(
                client_pacing_now_ns(),
                self.output_refresh.presentation_refresh_nsec(),
            ),
        };
        self.active_fifo_barriers.insert(surface_id, active);
        self.invalidate_surface_pacing_deadline_cache();
        self.rebuild_scene_work_index();
        self.surface_pacing_metrics.barriers_activated = self
            .surface_pacing_metrics
            .barriers_activated
            .saturating_add(1);
        self.trace_surface_pipeline_event(
            SurfacePipelineEvent::FifoBarrierSet,
            surface_id,
            commit_sequence,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        if let Some(readiness) = pacing.commit_timing_readiness {
            self.active_commit_timing_targets
                .entry(surface_id)
                .or_default()
                .push((surface_generation, commit_sequence, readiness));
            self.trace_surface_pipeline_event(
                SurfacePipelineEvent::CommitTimingCaptured,
                surface_id,
                commit_sequence,
                None,
                None,
                None,
                None,
                None,
                None,
            );
        }
    }

    pub(in crate::compositor) fn transaction_is_ready(
        &self,
        transaction: &PendingSurfaceTreeTransaction,
    ) -> bool {
        self.transaction_is_ready_after(transaction, None)
    }

    /// Readiness of `transaction` once `predecessor`, when given, has
    /// published right before it in the same readiness pass.
    pub(in crate::compositor) fn transaction_is_ready_after(
        &self,
        transaction: &PendingSurfaceTreeTransaction,
        predecessor: Option<&PendingSurfaceTreeTransaction>,
    ) -> bool {
        let dependencies_ready = match predecessor {
            None => self.content_update_dependencies_ready(transaction),
            Some(predecessor) => {
                transaction
                    .external_content_update_dependencies
                    .iter()
                    .all(|dependency| {
                        transaction_covers_content_update_ref(predecessor, *dependency)
                            || self.content_update_dependency_ready(transaction, *dependency)
                    })
            }
        };
        if !dependencies_ready {
            return false;
        }
        if self.partial_present_hold_blocks(transaction) {
            return false;
        }
        if let Some(requested) = transaction.commit_timing_request() {
            if transaction
                .commit_timing_readiness
                .is_some_and(|readiness| {
                    readiness.transaction_id != transaction.id
                        || readiness.requested_not_before != requested
                })
            {
                return false;
            }
            if !requested.is_due(self.presentation_clock)
                && !transaction
                    .commit_timing_readiness
                    .is_some_and(|readiness| {
                        client_pacing_now_ns() >= readiness.release_for_render_at.get()
                            && self.commit_timing_readiness_is_safe(readiness)
                    })
            {
                return false;
            }
        }
        self.surface_tree_parts_ready(&transaction.nodes, &transaction.dependencies)
    }

    pub(in crate::compositor) fn surface_tree_parts_ready(
        &self,
        nodes: &[(u32, CachedSubsurfaceCommit)],
        dependencies: &[SurfaceTreeAcquireDependency],
    ) -> bool {
        if !dependencies
            .iter()
            .all(|dependency| dependency.state == PendingAcquireState::Ready)
        {
            return false;
        }
        for (surface_id, commit) in nodes {
            if fifo_wait_blocks(
                commit.pacing,
                self.active_fifo_barriers.contains_key(surface_id),
            ) {
                return false;
            }
        }
        true
    }
}

impl CompositorState {
    pub(in crate::compositor) fn has_surface_pacing_work(&self) -> bool {
        !self.active_fifo_barriers.is_empty()
            || self.surface_transactions.next_parent_hold_deadline_ns().is_some()
            || self.surface_transactions.has_pending_trees()
            || self.has_pending_commit_timing()
    }

    pub(in crate::compositor) fn next_surface_pacing_deadline_ns(&self) -> Option<u64> {
        if !self.surface_pacing_deadline_cache_valid.get() {
            let mut deadline = self
                .active_fifo_barriers
                .values()
                .map(|barrier| barrier.fallback_deadline_ns)
                .min();
            let timing_deadline = self.next_commit_timing_release_deadline_ns();
            if let Some(target) = timing_deadline {
                deadline = Some(deadline.map_or(target, |current| current.min(target)));
            }
            self.surface_pacing_deadline_cache.set(deadline);
            self.surface_pacing_deadline_cache_valid.set(true);
            self.surface_pacing_deadline_recomputations.set(
                self.surface_pacing_deadline_recomputations
                    .get()
                    .saturating_add(1),
            );
        }
        let mut deadline = self.surface_pacing_deadline_cache.get();
        if let Some(close) = self.window_exit_payloads.pending_close_deadline_ns() {
            deadline = Some(deadline.map_or(close, |current| current.min(close)));
        }
        if let Some(hold) = self.surface_transactions.next_parent_hold_deadline_ns() {
            deadline = Some(deadline.map_or(hold, |current| current.min(hold)));
        }
        if let Some(hold) = self.next_partial_present_hold_deadline_ns() {
            deadline = Some(deadline.map_or(hold, |current| current.min(hold)));
        }
        if self.surface_pacing_readiness_pending() {
            let now = client_pacing_now_ns();
            Some(deadline.map_or(now, |deadline| deadline.min(now)))
        } else {
            deadline
        }
    }

    pub(in crate::compositor) fn next_commit_timing_planning_deadline_ns(&self) -> Option<u64> {
        self.commit_timing_planning_pending
            .then_some(client_pacing_now_ns())
    }
}

impl CompositorState {
    /// Progress ordered surface pacing and report whether it made the active
    /// scene visually newer.  The native scheduler uses this handoff to admit
    /// a render after blocked scene-work entries have been removed.
    pub(in crate::compositor) fn progress_surface_pacing(&mut self, now_ns: u64) -> bool {
        let scene_generation_before = self.scene_render_generation;
        self.expire_stale_subsurface_holds(now_ns);
        for root in self.window_exit_payloads.expired_pending_closes(now_ns) {
            self.cancel_pending_close(root);
        }
        let serviced_generation = self.surface_pacing_readiness_generation;
        let expired = self
            .active_fifo_barriers
            .iter()
            .filter_map(|(surface_id, barrier)| {
                (barrier.fallback_deadline_ns <= now_ns).then_some((*surface_id, *barrier))
            })
            .collect::<Vec<_>>();
        for (surface_id, barrier) in &expired {
            self.clear_fifo_barrier_claim(
                FifoBarrierClaim {
                    surface_id: *surface_id,
                    surface_generation: barrier.surface_generation,
                    fifo_barrier_generation: barrier.fifo_barrier_generation,
                    commit_sequence: barrier.commit_sequence,
                },
                FifoBarrierClearReason::ForwardProgressFallback,
            );
        }
        if !expired.is_empty() || self.surface_transactions.has_pending_trees() {
            self.commit_ready_surface_tree_transactions();
        }
        self.surface_pacing_serviced_generation = serviced_generation;
        self.scene_render_generation != scene_generation_before
    }

    pub(in crate::compositor) fn fifo_claims_for_frame(
        &self,
        surface_ids: impl IntoIterator<Item = u32>,
    ) -> Vec<FifoBarrierClaim> {
        surface_ids
            .into_iter()
            .filter_map(|surface_id| {
                let barrier = self.active_fifo_barriers.get(&surface_id)?;
                Some(FifoBarrierClaim {
                    surface_id,
                    surface_generation: barrier.surface_generation,
                    fifo_barrier_generation: barrier.fifo_barrier_generation,
                    commit_sequence: barrier.commit_sequence,
                })
            })
            .collect()
    }

    pub(in crate::compositor) fn clear_fifo_barrier_claim(
        &mut self,
        claim: FifoBarrierClaim,
        reason: FifoBarrierClearReason,
    ) {
        let matches = self
            .active_fifo_barriers
            .get(&claim.surface_id)
            .is_some_and(|active| {
                active.surface_generation == claim.surface_generation
                    && active.fifo_barrier_generation == claim.fifo_barrier_generation
                    && active.commit_sequence == claim.commit_sequence
            });
        if !matches {
            self.surface_pacing_metrics.stale_barrier_clear_attempts = self
                .surface_pacing_metrics
                .stale_barrier_clear_attempts
                .saturating_add(1);
            return;
        }
        self.active_fifo_barriers.remove(&claim.surface_id);
        self.trace_surface_pipeline_event(
            match reason {
                FifoBarrierClearReason::Presented => SurfacePipelineEvent::FifoBarrierPresented,
                FifoBarrierClearReason::ForwardProgressFallback => SurfacePipelineEvent::FifoBarrierFallback,
                FifoBarrierClearReason::SurfaceTeardown => SurfacePipelineEvent::FifoBarrierTeardown,
            },
            claim.surface_id,
            claim.commit_sequence,
            None, None, None, None, None, None,
        );
        self.invalidate_surface_pacing_deadline_cache();
        self.rebuild_scene_work_index();
        if reason != FifoBarrierClearReason::ForwardProgressFallback {
            self.note_surface_pacing_readiness_transition();
        }
        match reason {
            FifoBarrierClearReason::Presented => {
                self.surface_pacing_metrics.barriers_cleared_by_presentation = self
                    .surface_pacing_metrics
                    .barriers_cleared_by_presentation
                    .saturating_add(1);
            }
            FifoBarrierClearReason::ForwardProgressFallback
            | FifoBarrierClearReason::SurfaceTeardown => {
                self.surface_pacing_metrics.barriers_cleared_by_fallback = self
                    .surface_pacing_metrics
                    .barriers_cleared_by_fallback
                    .saturating_add(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::frame_batch::FrameCallbackPacingState;
    use crate::native::presentation_deadline::MonotonicTimestampNs;

    fn pending_tree(state: &CompositorState, index: usize) -> &PendingSurfaceTreeTransaction {
        state
            .surface_transactions
            .pending_tree_at_for_test(index)
            .expect("queued transaction")
    }

    #[test]
    fn timestamp_keeps_both_seconds_words_without_truncation() {
        let constraint = CommitTimingConstraint::from_protocol(0x1234_5678_9abc_def0, 7).unwrap();
        assert_eq!(constraint.seconds(), 0x1234_5678_9abc_def0);
        assert!(constraint.as_nanos().is_some());
    }

    #[test]
    fn maximum_protocol_timestamp_reports_unrepresentable_scheduler_deadline() {
        let constraint = CommitTimingConstraint::from_protocol(u64::MAX, 999_999_999).unwrap();
        assert!(constraint.as_nanos().is_some());
        let monotonic = PresentationTimestamp::from_microseconds(1, 0).unwrap();
        let realtime = PresentationTimestamp::from_microseconds(0, 0).unwrap();
        assert!(
            !constraint
                .scheduler_deadline(CommitTimingClockSample {
                    monotonic_before: monotonic,
                    monotonic_after: monotonic,
                    presentation_now: realtime,
                    presentation_clock: PresentationClock::Realtime,
                })
                .is_representable
        );
    }

    #[test]
    fn selected_timing_target_releases_before_presentation_time_and_remains_owned() {
        let mut state = CompositorState::default();
        let now = client_pacing_now_ns();
        let seconds = now / 1_000_000_000 + 60;
        let requested = CommitTimingConstraint::from_protocol(seconds, 0).unwrap();
        let mut commit = empty_cached_subsurface_commit();
        commit.pacing.commit_timing = Some(requested);
        state
            .surface_transactions
            .push_pending_tree(PendingSurfaceTreeTransaction {
                id: SurfaceTreeTransactionId::new(1),
                root_surface_id: 10,
                nodes: vec![(10, commit)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            });
        let candidate = state
            .commit_timing_planning_candidates()
            .into_iter()
            .next()
            .expect("timed transaction should produce a planning candidate");
        let readiness = CommitTimingReadiness {
            transaction_id: SurfaceTreeTransactionId::new(1),
            requested_not_before: requested,
            selected_monotonic_presentation_time: MonotonicTimestampNs::new(now + 61_000_000_000),
            release_for_render_at: MonotonicTimestampNs::new(now + 60_000_000_000),
            selected_sequence: 44,
            clock_generation: 7,
            clock_mapping: candidate.clock_mapping,
        };

        assert!(state.arm_commit_timing_target(readiness));
        assert!(!state.transaction_is_ready(pending_tree(&state, 0)));
        assert_eq!(
            state.next_surface_pacing_deadline_ns(),
            Some(readiness.release_for_render_at.get())
        );
        let recomputations = state.surface_pacing_deadline_recomputations();
        state.invalidate_pending_commit_timing_targets();
        assert_eq!(state.next_surface_pacing_deadline_ns(), None);
        assert_eq!(
            state.surface_pacing_deadline_recomputations(),
            recomputations + 1
        );
        state.arm_commit_timing_target(CommitTimingReadiness {
            release_for_render_at: MonotonicTimestampNs::new(0),
            ..readiness
        });
        assert!(state.transaction_is_ready(pending_tree(&state, 0)));

        let pacing = CapturedSurfacePacing {
            commit_timing: Some(requested),
            commit_timing_readiness: Some(readiness),
            ..CapturedSurfacePacing::default()
        };
        state.apply_captured_surface_pacing(10, SurfaceCommitSequence::initial(), pacing);
        let claims = state.commit_timing_claims_for_frame([10]);
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].readiness.selected_sequence, 44);
        assert_eq!(
            claims[0].readiness.selected_monotonic_presentation_time,
            MonotonicTimestampNs::new(now + 61_000_000_000)
        );
    }

    #[test]
    fn invalid_nanoseconds_are_rejected() {
        assert!(CommitTimingConstraint::from_protocol(1, 1_000_000_000).is_none());
    }

    #[test]
    fn realtime_mapping_never_wakes_before_the_target() {
        let constraint = CommitTimingConstraint::from_protocol(101, 0).unwrap();
        let monotonic = PresentationTimestamp::from_microseconds(50, 0).unwrap();
        let realtime = PresentationTimestamp::from_microseconds(100, 0).unwrap();
        assert_eq!(
            constraint
                .scheduler_deadline(CommitTimingClockSample {
                    monotonic_before: monotonic,
                    monotonic_after: monotonic,
                    presentation_now: realtime,
                    presentation_clock: PresentationClock::Realtime,
                })
                .monotonic_not_before
                .get(),
            51_000_000_000
        );
    }

    #[test]
    fn realtime_clock_sample_maps_future_protocol_time_into_monotonic_scheduler_time() {
        let constraint = CommitTimingConstraint::from_protocol(1000, 50_000_000).unwrap();
        let deadline = constraint.scheduler_deadline(CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(1000, 0).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        });

        assert_eq!(deadline.monotonic_not_before.get(), 100_050_000_000);
        assert!(deadline.is_representable);
    }

    #[test]
    fn realtime_mapping_uses_the_post_sample_monotonic_boundary() {
        let constraint = CommitTimingConstraint::from_protocol(1000, 16_667_000).unwrap();
        let monotonic_before = PresentationTimestamp::from_microseconds(100, 0).unwrap();
        let monotonic_after = PresentationTimestamp::from_microseconds(100, 100).unwrap();
        let deadline = constraint.scheduler_deadline(CommitTimingClockSample {
            monotonic_before,
            monotonic_after,
            presentation_now: PresentationTimestamp::from_microseconds(1000, 50).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        });

        assert_eq!(deadline.monotonic_not_before.get(), 100_016_717_000);
        assert!(deadline.monotonic_not_before.get() > 100_016_617_000);
    }

    #[test]
    fn realtime_mapping_rounds_a_target_up_to_the_next_refresh_boundary() {
        let requested = CommitTimingConstraint::from_protocol(1000, 16_667_000).unwrap();
        let sample = CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 100).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(1000, 50).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        };
        let deadline = requested.scheduler_deadline(sample);
        let mut planner = crate::native::presentation_deadline::PresentationDeadlinePlanner::new(
            Duration::from_nanos(16_666_667),
        );
        planner.note_presented(MonotonicTimestampNs::new(100_000_000_000));
        let target = planner
            .plan_not_before(
                MonotonicTimestampNs::new(100_000_000_000),
                deadline.monotonic_not_before,
                Duration::ZERO,
            )
            .unwrap();

        assert!(target.presentation_time >= deadline.monotonic_not_before);
        assert_eq!(target.sequence, 3);
    }

    #[test]
    fn realtime_clock_sample_treats_already_due_target_as_immediate() {
        let constraint = CommitTimingConstraint::from_protocol(999, 999_999_999).unwrap();
        let deadline = constraint.scheduler_deadline(CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(1000, 0).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        });

        assert_eq!(deadline.monotonic_not_before.get(), 100_000_000_000);
    }

    #[test]
    fn monotonic_clock_sample_keeps_the_protocol_timestamp_in_scheduler_domain() {
        let constraint = CommitTimingConstraint::from_protocol(101, 50_000_000).unwrap();
        let deadline = constraint.scheduler_deadline(CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            presentation_clock: PresentationClock::Monotonic,
        });

        assert_eq!(deadline.monotonic_not_before.get(), 101_050_000_000);
        assert!(deadline.is_representable);
    }

    #[test]
    fn realtime_backward_jump_invalidates_an_old_selected_target() {
        let requested = CommitTimingConstraint::from_protocol(1001, 0).unwrap();
        let initial_sample = CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(1000, 0).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        };
        let initial_deadline = requested.scheduler_deadline(initial_sample);
        let readiness = CommitTimingReadiness {
            transaction_id: SurfaceTreeTransactionId::new(1),
            requested_not_before: requested,
            selected_monotonic_presentation_time: initial_deadline.monotonic_not_before,
            release_for_render_at: MonotonicTimestampNs::new(100_500_000_000),
            selected_sequence: 1,
            clock_generation: 1,
            clock_mapping: CommitTimingClockMappingMetadata {
                sample: initial_sample,
                monotonic_not_before: initial_deadline.monotonic_not_before,
                is_representable: initial_deadline.is_representable,
            },
        };
        let backward_sample = CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 500_000).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 500_000).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(999, 500_000).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        };

        assert_eq!(
            revalidate_commit_timing_readiness(readiness, backward_sample),
            CommitTimingRevalidation::Replan
        );
    }

    #[test]
    fn realtime_forward_jump_makes_the_original_constraint_already_due() {
        let requested = CommitTimingConstraint::from_protocol(1001, 0).unwrap();
        let initial_sample = CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(1000, 0).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        };
        let initial_deadline = requested.scheduler_deadline(initial_sample);
        let readiness = CommitTimingReadiness {
            transaction_id: SurfaceTreeTransactionId::new(1),
            requested_not_before: requested,
            selected_monotonic_presentation_time: initial_deadline.monotonic_not_before,
            release_for_render_at: MonotonicTimestampNs::new(100_500_000_000),
            selected_sequence: 1,
            clock_generation: 1,
            clock_mapping: CommitTimingClockMappingMetadata {
                sample: initial_sample,
                monotonic_not_before: initial_deadline.monotonic_not_before,
                is_representable: initial_deadline.is_representable,
            },
        };
        let forward_sample = CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 500_000).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 500_000).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(1002, 0).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        };

        assert_eq!(
            revalidate_commit_timing_readiness(readiness, forward_sample),
            CommitTimingRevalidation::AlreadyDue
        );
    }

    #[test]
    fn repeated_realtime_backward_jumps_replan_with_finite_progress() {
        let requested = CommitTimingConstraint::from_protocol(1001, 0).unwrap();
        let initial_sample = CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(1000, 0).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        };
        let initial_deadline = requested.scheduler_deadline(initial_sample);
        let mut readiness = CommitTimingReadiness {
            transaction_id: SurfaceTreeTransactionId::new(1),
            requested_not_before: requested,
            selected_monotonic_presentation_time: initial_deadline.monotonic_not_before,
            release_for_render_at: MonotonicTimestampNs::new(100_500_000_000),
            selected_sequence: 1,
            clock_generation: 1,
            clock_mapping: CommitTimingClockMappingMetadata {
                sample: initial_sample,
                monotonic_not_before: initial_deadline.monotonic_not_before,
                is_representable: initial_deadline.is_representable,
            },
        };
        for (monotonic_seconds, realtime_seconds) in [(100, 999), (101, 998)] {
            let sample = CommitTimingClockSample {
                monotonic_before: PresentationTimestamp::from_microseconds(monotonic_seconds, 0)
                    .unwrap(),
                monotonic_after: PresentationTimestamp::from_microseconds(monotonic_seconds, 0)
                    .unwrap(),
                presentation_now: PresentationTimestamp::from_microseconds(realtime_seconds, 0)
                    .unwrap(),
                presentation_clock: PresentationClock::Realtime,
            };
            assert_eq!(
                revalidate_commit_timing_readiness(readiness, sample),
                CommitTimingRevalidation::Replan
            );
            let deadline = requested.scheduler_deadline(sample);
            assert!(deadline.is_representable);
            readiness.selected_monotonic_presentation_time = deadline.monotonic_not_before;
            readiness.clock_mapping = CommitTimingClockMappingMetadata {
                sample,
                monotonic_not_before: deadline.monotonic_not_before,
                is_representable: deadline.is_representable,
            };
        }
    }

    #[test]
    fn maximum_realtime_protocol_target_keeps_a_finite_recheck_deadline() {
        let constraint = CommitTimingConstraint::from_protocol(u64::MAX, 999_999_999).unwrap();
        let deadline = constraint.scheduler_deadline(CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(1000, 0).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        });

        assert!(!deadline.is_representable);
        assert!(deadline.recheck_at.get() > 100_000_000_000);
    }

    #[test]
    fn equal_timestamps_in_independent_root_heads_are_all_planned() {
        let mut state = CompositorState::default();
        let requested = CommitTimingConstraint::from_protocol(1, 0).unwrap();
        let mut first = empty_cached_subsurface_commit();
        first.pacing.commit_timing = Some(requested);
        let mut second = empty_cached_subsurface_commit();
        second.pacing.commit_timing = Some(requested);
        let first_id = state
            .surface_transactions
            .allocate_surface_tree_transaction_id();
        let second_id = state
            .surface_transactions
            .allocate_surface_tree_transaction_id();
        state.surface_transactions.install_pending_trees_for_test([
            PendingSurfaceTreeTransaction {
                id: first_id,
                root_surface_id: 1,
                nodes: vec![(1, first)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
            PendingSurfaceTreeTransaction {
                id: second_id,
                root_surface_id: 2,
                nodes: vec![(2, second)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
        ]);

        let candidates = state.commit_timing_planning_candidates();
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.transaction_id)
                .collect::<Vec<_>>(),
            vec![first_id, second_id]
        );
        for candidate in candidates {
            assert!(state.arm_commit_timing_target(CommitTimingReadiness {
                transaction_id: candidate.transaction_id,
                requested_not_before: requested,
                selected_monotonic_presentation_time: candidate.monotonic_not_before,
                release_for_render_at: MonotonicTimestampNs::new(0),
                selected_sequence: 1,
                clock_generation: 1,
                clock_mapping: candidate.clock_mapping,
            }));
        }
        assert_eq!(
            state
                .surface_pacing_metrics
                .equal_timestamp_independent_plans,
            2
        );
        assert!(
            state
                .surface_transactions
                .pending_trees()
                .all(|transaction| { transaction.commit_timing_readiness.is_some() })
        );
        assert!(state.commit_timing_planning_candidates().is_empty());
        state.invalidate_pending_commit_timing_targets();
        assert_eq!(state.commit_timing_planning_candidates().len(), 2);
    }

    #[test]
    fn same_root_equal_timestamp_keeps_the_second_transaction_ordered() {
        let mut state = CompositorState::default();
        let requested = CommitTimingConstraint::from_protocol(1, 0).unwrap();
        let mut first = empty_cached_subsurface_commit();
        first.pacing.commit_timing = Some(requested);
        let mut second = empty_cached_subsurface_commit();
        second.pacing.commit_timing = Some(requested);
        let first_id = state
            .surface_transactions
            .allocate_surface_tree_transaction_id();
        let second_id = state
            .surface_transactions
            .allocate_surface_tree_transaction_id();
        state.surface_transactions.install_pending_trees_for_test([
            PendingSurfaceTreeTransaction {
                id: first_id,
                root_surface_id: 4,
                nodes: vec![(4, first)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
            PendingSurfaceTreeTransaction {
                id: second_id,
                root_surface_id: 4,
                nodes: vec![(4, second)],
                publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                dependencies: Vec::new(),
                external_content_update_dependencies: Vec::new(),
                commit_timing_readiness: None,
                received_at: Instant::now(),
            },
        ]);

        assert_eq!(
            state
                .commit_timing_planning_candidates()
                .into_iter()
                .map(|candidate| candidate.transaction_id)
                .collect::<Vec<_>>(),
            vec![first_id]
        );
        assert!(
            state
                .commit_timing_planning_candidate_for_id(second_id)
                .is_none()
        );
        state
            .surface_transactions
            .take_pending_tree_at(0)
            .expect("queued transaction");
        assert_eq!(
            state
                .commit_timing_planning_candidates()
                .into_iter()
                .map(|candidate| candidate.transaction_id)
                .collect::<Vec<_>>(),
            vec![second_id]
        );
    }

    #[test]
    fn submission_safety_is_scoped_to_the_prepared_frame_batch() {
        let mut state = CompositorState::default();
        let sample = state
            .current_commit_timing_clock_sample()
            .expect("test clock sample should be available");
        let readiness = CommitTimingReadiness {
            transaction_id: SurfaceTreeTransactionId::new(1),
            requested_not_before: CommitTimingConstraint::from_protocol(0, 0).unwrap(),
            selected_monotonic_presentation_time: MonotonicTimestampNs::new(u64::MAX),
            release_for_render_at: MonotonicTimestampNs::new(u64::MAX),
            selected_sequence: 1,
            clock_generation: 1,
            clock_mapping: CommitTimingClockMappingMetadata {
                sample,
                monotonic_not_before: MonotonicTimestampNs::new(0),
                is_representable: true,
            },
        };
        let claim = CommitTimingTargetClaim {
            surface_id: 10,
            surface_generation: 1,
            commit_sequence: SurfaceCommitSequence::initial(),
            readiness,
        };
        let blocked_batch = CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(1).expect("test batch ID is nonzero"),
        );
        let unrelated_batch = CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(2).expect("test batch ID is nonzero"),
        );
        let empty_batch = |frame_id, claims| CompositorFrameBatch {
            frame_id,
            lock_output: None,
                handoff_shell_mask: 0,
            callbacks: Vec::new(),
            callback_timing: None,
            callback_commit_ns: None,
            callback_render_completed_ns: None,
            callback_admission_ns: None,
            callback_pacing_state: FrameCallbackPacingState::Captured,
            callback_settlement: FrameCallbackSettlement::default(),
            callback_terminal_ownership_checked: false,
            presentation_samples_bound: false,
            presentation_feedbacks: Vec::new(),
            dmabuf_releases_to_complete_on_present: Vec::new(),
            fifo_barrier_claims: Vec::new(),
            commit_timing_target_claims: claims,
            surface_damage: None,
        };
        state
            .frame_batches
            .insert(blocked_batch, empty_batch(1, vec![claim]));
        state
            .frame_batches
            .insert(unrelated_batch, empty_batch(2, Vec::new()));

        assert!(!state.commit_timing_submission_is_safe_for_batch(
            blocked_batch,
            MonotonicTimestampNs::new(0),
            1,
        ));
        assert!(state.commit_timing_submission_is_safe_for_batch(
            unrelated_batch,
            MonotonicTimestampNs::new(0),
            1,
        ));
    }

    #[test]
    fn direct_submission_without_a_claim_ignores_unrelated_future_timing() {
        let mut state = CompositorState::default();
        let sample = state
            .current_commit_timing_clock_sample()
            .expect("test clock sample should be available");
        let unrelated_readiness = CommitTimingReadiness {
            transaction_id: SurfaceTreeTransactionId::new(7),
            requested_not_before: CommitTimingConstraint::from_protocol(u64::MAX, 0).unwrap(),
            selected_monotonic_presentation_time: MonotonicTimestampNs::new(u64::MAX),
            release_for_render_at: MonotonicTimestampNs::new(u64::MAX),
            selected_sequence: 7,
            clock_generation: 1,
            clock_mapping: CommitTimingClockMappingMetadata {
                sample,
                monotonic_not_before: MonotonicTimestampNs::new(u64::MAX),
                is_representable: false,
            },
        };
        state.active_commit_timing_targets.insert(
            700,
            vec![(1, SurfaceCommitSequence::initial(), unrelated_readiness)],
        );
        let direct_batch = CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(70).expect("test batch ID is nonzero"),
        );
        state.frame_batches.insert(
            direct_batch,
            CompositorFrameBatch {
                frame_id: 70,
                lock_output: None,
                handoff_shell_mask: 0,
                callbacks: Vec::new(),
                callback_timing: None,
                callback_commit_ns: None,
                callback_render_completed_ns: None,
                callback_admission_ns: None,
                callback_pacing_state: FrameCallbackPacingState::Captured,
                callback_settlement: FrameCallbackSettlement::default(),
                callback_terminal_ownership_checked: false,
                presentation_samples_bound: false,
                presentation_feedbacks: Vec::new(),
                dmabuf_releases_to_complete_on_present: Vec::new(),
                fifo_barrier_claims: Vec::new(),
                commit_timing_target_claims: Vec::new(),
                surface_damage: None,
            },
        );

        assert!(state.commit_timing_submission_is_safe_for_batch(
            direct_batch,
            MonotonicTimestampNs::new(0),
            1,
        ));
    }

    #[test]
    fn direct_submission_with_its_monotonic_claim_waits_then_proceeds() {
        let mut state = CompositorState::default();
        let sample = state
            .current_commit_timing_clock_sample()
            .expect("test clock sample should be available");
        let selected = MonotonicTimestampNs::new(
            timestamp_as_nanos_u128(sample.monotonic_after) as u64 + 1_000_000,
        );
        let claim = CommitTimingTargetClaim {
            surface_id: 71,
            surface_generation: 1,
            commit_sequence: SurfaceCommitSequence::initial(),
            readiness: CommitTimingReadiness {
                transaction_id: SurfaceTreeTransactionId::new(71),
                requested_not_before: CommitTimingConstraint::from_protocol(0, 0).unwrap(),
                selected_monotonic_presentation_time: selected,
                release_for_render_at: MonotonicTimestampNs::new(0),
                selected_sequence: 71,
                clock_generation: 1,
                clock_mapping: CommitTimingClockMappingMetadata {
                    sample,
                    monotonic_not_before: MonotonicTimestampNs::new(0),
                    is_representable: true,
                },
            },
        };
        let direct_batch = CompositorFrameBatchId::new(
            std::num::NonZeroU64::new(71).expect("test batch ID is nonzero"),
        );
        state.frame_batches.insert(
            direct_batch,
            CompositorFrameBatch {
                frame_id: 71,
                lock_output: None,
                handoff_shell_mask: 0,
                callbacks: Vec::new(),
                callback_timing: None,
                callback_commit_ns: None,
                callback_render_completed_ns: None,
                callback_admission_ns: None,
                callback_pacing_state: FrameCallbackPacingState::Captured,
                callback_settlement: FrameCallbackSettlement::default(),
                callback_terminal_ownership_checked: false,
                presentation_samples_bound: false,
                presentation_feedbacks: Vec::new(),
                dmabuf_releases_to_complete_on_present: Vec::new(),
                fifo_barrier_claims: Vec::new(),
                commit_timing_target_claims: vec![claim],
                surface_damage: None,
            },
        );

        assert!(!state.commit_timing_submission_is_safe_for_batch(
            direct_batch,
            MonotonicTimestampNs::new(0),
            1,
        ));
        assert!(state.commit_timing_submission_is_safe_for_batch(direct_batch, selected, 1,));
        // Old refresh generation is not a permanent veto after the actual
        // protocol deadline has elapsed. The new reservation still governs.
        assert!(state.commit_timing_submission_is_safe_for_batch(direct_batch, selected, 2,));
        let future = CommitTimingConstraint::from_protocol(
            client_pacing_now_ns() / 1_000_000_000 + 60, 0,
        ).unwrap();
        state.frame_batches.get_mut(&direct_batch).unwrap()
            .commit_timing_target_claims[0].readiness.requested_not_before = future;
        assert!(!state.commit_timing_submission_is_safe_for_batch(direct_batch, selected, 2,));
    }

    #[test]
    fn direct_realtime_backward_and_forward_revalidation_share_timing_rules() {
        let requested = CommitTimingConstraint::from_protocol(1001, 0).unwrap();
        let initial_sample = CommitTimingClockSample {
            monotonic_before: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            monotonic_after: PresentationTimestamp::from_microseconds(100, 0).unwrap(),
            presentation_now: PresentationTimestamp::from_microseconds(1000, 0).unwrap(),
            presentation_clock: PresentationClock::Realtime,
        };
        let initial_deadline = requested.scheduler_deadline(initial_sample);
        let readiness = CommitTimingReadiness {
            transaction_id: SurfaceTreeTransactionId::new(72),
            requested_not_before: requested,
            selected_monotonic_presentation_time: initial_deadline.monotonic_not_before,
            release_for_render_at: MonotonicTimestampNs::new(100_500_000_000),
            selected_sequence: 72,
            clock_generation: 1,
            clock_mapping: CommitTimingClockMappingMetadata {
                sample: initial_sample,
                monotonic_not_before: initial_deadline.monotonic_not_before,
                is_representable: true,
            },
        };
        assert_eq!(
            revalidate_commit_timing_readiness(
                readiness,
                CommitTimingClockSample {
                    monotonic_before: PresentationTimestamp::from_microseconds(100, 500_000)
                        .unwrap(),
                    monotonic_after: PresentationTimestamp::from_microseconds(100, 500_000)
                        .unwrap(),
                    presentation_now: PresentationTimestamp::from_microseconds(999, 500_000)
                        .unwrap(),
                    presentation_clock: PresentationClock::Realtime,
                },
            ),
            CommitTimingRevalidation::Replan
        );
        assert_eq!(
            revalidate_commit_timing_readiness(
                readiness,
                CommitTimingClockSample {
                    monotonic_before: PresentationTimestamp::from_microseconds(100, 500_000)
                        .unwrap(),
                    monotonic_after: PresentationTimestamp::from_microseconds(100, 500_000)
                        .unwrap(),
                    presentation_now: PresentationTimestamp::from_microseconds(1002, 0).unwrap(),
                    presentation_clock: PresentationClock::Realtime,
                },
            ),
            CommitTimingRevalidation::AlreadyDue
        );
    }
    #[test]
    fn non_evictable_queue_rejects_an_ordinary_incoming_transaction() {
        let display = wayland_server::Display::<CompositorState>::new().expect("test display");
        let mut display_handle = display.handle();
        let (server_end, _peer) = std::os::unix::net::UnixStream::pair().expect("test client");
        let client = display_handle
            .insert_client(server_end, std::sync::Arc::new(()))
            .expect("insert test client");
        let mut state = CompositorState::default();
        let surface =
            state.test_create_unmapped_surface_resource_at_version(&client, &display_handle, 1);
        let surface_id = crate::compositor::compositor_surface_id(&surface);
        state.surface_presentation_generations.insert(surface_id, 1);
        let requested = CommitTimingConstraint::from_protocol(
            client_pacing_now_ns() / 1_000_000_000 + 3_600,
            0,
        )
        .unwrap();
        for index in 0..MAX_SURFACE_TREE_TRANSACTIONS_PER_ROOT as u32 {
            let mut commit = empty_cached_subsurface_commit();
            commit.pacing.commit_timing = Some(requested);
            state
                .surface_transactions
                .push_pending_tree(PendingSurfaceTreeTransaction {
                    id: SurfaceTreeTransactionId::new(index as u64 + 1),
                    root_surface_id: surface_id,
                    nodes: vec![(surface_id, commit)],
                    publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                    dependencies: Vec::new(),
                    external_content_update_dependencies: Vec::new(),
                    commit_timing_readiness: None,
                    received_at: Instant::now(),
                });
        }

        state.queue_waiting_surface_tree(
            surface_id,
            vec![(surface_id, empty_cached_subsurface_commit())],
            Vec::new(),
        );

        assert_eq!(
            state.surface_transactions.pending_tree_count(),
            MAX_SURFACE_TREE_TRANSACTIONS_PER_ROOT
        );
        assert_eq!(state.take_client_resource_exhaustions().len(), 1);
        assert_eq!(
            state
                .surface_pacing_metrics
                .queue_admission_resource_exhaustion,
            1
        );
    }

    #[test]
    fn queue_capacity_rejects_a_blocked_transaction_without_evicting_an_admitted_tree() {
        let display = wayland_server::Display::<CompositorState>::new().expect("test display");
        let mut display_handle = display.handle();
        let (server_end, _peer) = std::os::unix::net::UnixStream::pair().expect("test client");
        let client = display_handle
            .insert_client(server_end, std::sync::Arc::new(()))
            .expect("insert test client");
        let mut state = CompositorState::default();
        let surface =
            state.test_create_unmapped_surface_resource_at_version(&client, &display_handle, 1);
        let surface_id = crate::compositor::compositor_surface_id(&surface);
        state.surface_presentation_generations.insert(surface_id, 1);
        for index in 0..MAX_SURFACE_TREE_TRANSACTIONS_PER_ROOT as u32 {
            state
                .surface_transactions
                .push_pending_tree(PendingSurfaceTreeTransaction {
                    id: SurfaceTreeTransactionId::new(index as u64 + 1),
                    root_surface_id: surface_id,
                    nodes: vec![(surface_id, empty_cached_subsurface_commit())],
                    publication_lifetimes: SurfaceTreeNodeLifetimes::Synthetic,
                    dependencies: vec![SurfaceTreeAcquireDependency {
                        surface_commit_id: SurfaceCommitId::for_tests(index as u64 + 20),
                        commit_id: AcquireCommitId::for_tests(index as u64 + 30),
                        surface_id,
                        owner_client_id: None,
                        surface_presentation_generation: None,
                        buffer_id: index + 40,
                        acquire: ExplicitSyncPoint::for_tests_with_signal_script(
                            index + 50,
                            u64::from(index + 60),
                            [false],
                        ),
                        state: PendingAcquireState::EventfdBacked,
                    }],
                    external_content_update_dependencies: Vec::new(),
                    commit_timing_readiness: None,
                    received_at: Instant::now(),
                });
        }
        let admitted_ids = state
            .surface_transactions
            .pending_trees()
            .map(|transaction| transaction.id)
            .collect::<Vec<_>>();

        state.queue_waiting_surface_tree(
            surface_id,
            vec![(surface_id, empty_cached_subsurface_commit())],
            Vec::new(),
        );

        assert_eq!(
            state
                .surface_transactions
                .pending_trees()
                .map(|transaction| transaction.id)
                .collect::<Vec<_>>(),
            admitted_ids
        );
        assert_eq!(state.take_client_resource_exhaustions().len(), 1);
    }

    #[test]
    fn fallback_is_refresh_aware_but_finite() {
        assert_eq!(fifo_forward_progress_deadline(10, 60_000_000), 75_000_010);
        assert_eq!(fifo_forward_progress_deadline(10, 6_060_606), 34_000_010);
    }

    #[test]
    fn stable_surface_pacing_deadline_queries_use_the_cached_minimum() {
        let mut state = CompositorState::default();
        state.active_fifo_barriers.insert(
            11,
            ActiveFifoBarrier {
                surface_generation: 1,
                fifo_barrier_generation: FifoBarrierGeneration::new(1),
                commit_sequence: SurfaceCommitSequence::initial(),
                fallback_deadline_ns: 123,
            },
        );
        state.rebuild_scene_work_index();

        assert_eq!(state.next_surface_pacing_deadline_ns(), Some(123));
        assert_eq!(state.next_surface_pacing_deadline_ns(), Some(123));
        assert_eq!(state.surface_pacing_deadline_recomputations(), 1);

        state.note_surface_pacing_readiness_transition();
        assert!(
            state
                .next_surface_pacing_deadline_ns()
                .is_some_and(|deadline| deadline <= client_pacing_now_ns())
        );
    }

    #[test]
    fn unrelated_scene_work_rebuild_does_not_invalidate_pacing_deadline_cache() {
        let mut state = CompositorState::default();
        state.active_fifo_barriers.insert(
            11,
            ActiveFifoBarrier {
                surface_generation: 1,
                fifo_barrier_generation: FifoBarrierGeneration::new(1),
                commit_sequence: SurfaceCommitSequence::initial(),
                fallback_deadline_ns: 123,
            },
        );
        state.rebuild_scene_work_index();

        assert_eq!(state.next_surface_pacing_deadline_ns(), Some(123));
        let recomputations = state.surface_pacing_deadline_recomputations();

        state.rebuild_scene_work_index();

        assert_eq!(state.next_surface_pacing_deadline_ns(), Some(123));
        assert_eq!(
            state.surface_pacing_deadline_recomputations(),
            recomputations
        );
    }

    #[test]
    fn fifo_terminal_trace_distinguishes_presentation_fallback_and_teardown() {
        let mut state = CompositorState::default();
        state.surface_pipeline_trace =
            crate::compositor::surface_pipeline_trace::SurfacePipelineTrace::new(true, 16);
        for (i, reason) in [
            FifoBarrierClearReason::Presented,
            FifoBarrierClearReason::ForwardProgressFallback,
            FifoBarrierClearReason::SurfaceTeardown,
        ].into_iter().enumerate() {
            let sequence = SurfaceCommitSequence(i as u64 + 1);
            let claim = FifoBarrierClaim {
                surface_id: 11,
                surface_generation: 1,
                fifo_barrier_generation: FifoBarrierGeneration::new(i as u64 + 1),
                commit_sequence: sequence,
            };
            state.active_fifo_barriers.insert(11, ActiveFifoBarrier {
                surface_generation: claim.surface_generation,
                fifo_barrier_generation: claim.fifo_barrier_generation,
                commit_sequence: sequence,
                fallback_deadline_ns: 123,
            });
            state.clear_fifo_barrier_claim(claim, reason);
            // Repeated/stale completion must not emit another terminal event.
            state.clear_fifo_barrier_claim(claim, reason);
        }
        let actual = state.surface_pipeline_trace.records()
            .map(|r| (r.kind, r.commit_sequence)).collect::<Vec<_>>();
        assert_eq!(actual, vec![
            (SurfacePipelineEvent::FifoBarrierPresented, SurfaceCommitSequence(1)),
            (SurfacePipelineEvent::FifoBarrierFallback, SurfaceCommitSequence(2)),
            (SurfacePipelineEvent::FifoBarrierTeardown, SurfaceCommitSequence(3)),
        ]);
        assert_eq!(state.surface_pacing_metrics.stale_barrier_clear_attempts, 3);
    }

    #[test]
    fn clearing_a_fifo_barrier_invalidates_the_pacing_deadline_cache() {
        let mut state = CompositorState::default();
        let claim = FifoBarrierClaim {
            surface_id: 11,
            surface_generation: 1,
            fifo_barrier_generation: FifoBarrierGeneration::new(1),
            commit_sequence: SurfaceCommitSequence::initial(),
        };
        state.active_fifo_barriers.insert(
            claim.surface_id,
            ActiveFifoBarrier {
                surface_generation: claim.surface_generation,
                fifo_barrier_generation: claim.fifo_barrier_generation,
                commit_sequence: claim.commit_sequence,
                fallback_deadline_ns: 123,
            },
        );
        state.rebuild_scene_work_index();

        assert_eq!(state.next_surface_pacing_deadline_ns(), Some(123));
        let recomputations = state.surface_pacing_deadline_recomputations();
        state.clear_fifo_barrier_claim(claim, FifoBarrierClearReason::ForwardProgressFallback);

        assert_eq!(state.next_surface_pacing_deadline_ns(), None);
        assert_eq!(
            state.surface_pacing_deadline_recomputations(),
            recomputations + 1
        );
    }

    #[test]
    fn synchronized_wait_capture_remains_authoritative_after_mode_changes() {
        let ignored_at_commit = CapturedSurfacePacing {
            fifo_wait_barrier: true,
            fifo_wait_ignored_for_synchronized_subsurface: true,
            ..CapturedSurfacePacing::default()
        };
        let applied_at_commit = CapturedSurfacePacing {
            fifo_wait_barrier: true,
            fifo_wait_ignored_for_synchronized_subsurface: false,
            ..CapturedSurfacePacing::default()
        };

        assert!(!fifo_wait_blocks(ignored_at_commit, true));
        assert!(fifo_wait_blocks(applied_at_commit, true));
    }
}
