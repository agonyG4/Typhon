use super::*;

impl AtomicOutputSwapchain {
    pub(crate) fn ready_submit_window(&self) -> Option<KmsSubmitWindow> {
        self.ready
            .as_ref()
            .and_then(RenderedOutputFrame::fixed_submit_window)
    }

    pub(crate) fn pending_frame_mut(&mut self) -> Option<&mut RenderedOutputFrame> {
        self.pending.as_mut().map(|pending| &mut pending.frame)
    }

    pub(crate) fn ready_fence_scheduling_readiness(&self) -> io::Result<oblivion_one::native::sync_file::FenceReadiness> {
        self.ready.as_ref().ok_or_else(|| io::Error::other("no rendered output frame is ready"))?
            .render_fence.scheduling_readiness()
    }

    pub(crate) fn ready_render_fence_is_signaled(&self) -> io::Result<bool> {
        self.ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?
            .render_fence
            .is_signaled_nonblocking()
    }

    /// Hint the exact fence that will be transferred to the KMS worker.
    /// This is advisory only: it must never consume or wait on the fence.
    pub(crate) fn hint_ready_worker_fence(
        &self,
        now_ns: u64,
    ) -> io::Result<Option<oblivion_one::native::sync_file::SyncFileDeadlineHint>> {
        let frame = self
            .ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?;
        let Some(deadline_ns) = worker_fence_deadline(frame.reservation, frame.presentation_timing)
        else {
            return Ok(None);
        };
        frame.render_fence.apply_deadline_hint(deadline_ns, now_ns)
    }

    pub(crate) fn ready_worker_fence_deadline(&self, now: u64, prediction: Option<u64>) -> Option<u64> {
        let frame = self.ready.as_ref()?;
        adaptive_worker_fence_deadline(frame.reservation, frame.presentation_timing, now, prediction)
    }

    pub(crate) fn apply_ready_worker_fence_deadline(&self, deadline: u64, now: u64)
        -> io::Result<Option<oblivion_one::native::sync_file::SyncFileDeadlineHint>>
    {
        self.ready.as_ref().ok_or_else(|| io::Error::other("no rendered output frame is ready"))?
            .render_fence.apply_deadline_hint(deadline, now)
    }

    pub(crate) fn ready_render_fence_fd(&self) -> Option<RawFd> {
        self.ready
            .as_ref()?
            .render_fence
            .readiness_fd()
            .map(AsRawFd::as_raw_fd)
    }

    pub(crate) fn duplicate_ready_render_completion_fd(&self) -> io::Result<OwnedFd> {
        self.ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?
            .render_fence
            .duplicate_completion_fd()
    }

    pub(crate) fn pending_timing_fd(&self) -> Option<RawFd> {
        self.pending
            .as_ref()?
            .frame
            .render_fence
            .timing_fd()
            .map(AsRawFd::as_raw_fd)
    }

    pub(crate) fn ready_primary_coverage(&self) -> Option<&crate::egl_renderer::primary_coverage::PrimaryCoverage> {
        self.ready.as_ref().map(|frame| frame.scene_commit.primary_coverage())
    }

    pub(crate) fn split_ready_has_required_coverage(&self, epoch: crate::native_output::OutputEpochId) -> bool {
        self.ready.as_ref().is_some_and(|frame| {
            !frame.scene_commit.primary_is_complete()
                && frame.reservation.fixed_target().is_some_and(|target| target.is_binding() && !target.estimated)
                && frame.overlay_plan.as_ref().is_some_and(|plan|
                    plan.required_epoch_matches(epoch) && plan.required_coverage_matches(
                        OutputFrameIdentitySnapshot::from(frame), frame.scene_commit.primary_coverage()))
        })
    }

    pub(crate) fn take_worker_queued_overlay_plan(&mut self, token: PageFlipToken) -> Option<Box<crate::native_output::scanout::FrozenOverlayPlan>> {
        let queued = self.worker_queued.as_mut().filter(|queued| queued.token == token)?;
        queued.frame.overlay_plan.take()
    }

    pub(crate) fn ready_slot(&self) -> Option<OutputSlotId> {
        self.ready.as_ref().map(|ready| ready.slot)
    }

    pub(crate) fn ready_transaction_id(&self) -> Option<OutputTransactionId> {
        self.ready.as_ref().map(|ready| ready.transaction_id)
    }

    pub(crate) const fn rendering_slot(&self) -> Option<OutputSlotId> {
        self.rendering
    }

    pub(crate) const fn rendering_reservation(&self) -> Option<FramePresentationReservation> {
        self.rendering_reservation
    }

    pub(crate) fn quarantine_slot_id(&self) -> Option<OutputSlotId> {
        self.quarantine.as_ref().map(|quarantine| quarantine.slot)
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        self.quarantine.is_some()
    }

    pub(crate) fn free_slot_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| self.slot_is_free(*slot))
            .count()
    }
}

// Fixed and variable domains must remain separate. A VRR preference is a
// soft GPU scheduling hint, never a transaction expiry or a vblank deadline.
fn worker_fence_deadline(
    reservation: FramePresentationReservation,
    timing: KmsPresentationTiming,
) -> Option<u64> {
    use oblivion_one::native::presentation_timing::PresentationTiming;
    match (reservation, timing) {
        (FramePresentationReservation::Fixed(target), KmsPresentationTiming::Fixed(window))
            if target.presentation_time.get() == window.target_presentation_ns() =>
        {
            Some(window.commit_complete_deadline_ns())
        }
        (
            FramePresentationReservation::Variable(reservation),
            KmsPresentationTiming::Variable { .. },
        ) => match reservation.timing() {
            PresentationTiming::VrrWindow {
                preferred_present, ..
            } => Some(preferred_present.get()),
            _ => None,
        },
        _ => None,
    }
}

fn adaptive_worker_fence_deadline(
    reservation: FramePresentationReservation, timing: KmsPresentationTiming,
    now: u64, prediction: Option<u64>,
) -> Option<u64> {
    let deadline = worker_fence_deadline(reservation, timing)?;
    if deadline <= now { return None; }
    if let (FramePresentationReservation::Fixed(target), Some(window), Some(predicted)) =
        (reservation, timing.fixed_submit_window(), prediction)
        && !target.estimated && target.is_binding()
    {
        let earlier = deadline.saturating_sub(window.dispatch_budget_ns());
        if predicted >= earlier && earlier > now { return Some(earlier); }
    }
    Some(deadline)
}

#[cfg(test)]
mod fence_deadline_tests {
    use super::*;
    use crate::native_output::presentation::transaction::VariablePresentationReservation;
    use oblivion_one::native::buffering::{PresentationOpportunity, PresentationOpportunityId};
    use oblivion_one::native::presentation_timing::PresentationTiming;
    use std::time::Duration;

    #[test]
    fn fixed_worker_hint_reserves_the_apply_guard_and_rejects_stale_target() {
        let presentation_time = MonotonicTimestampNs::new(100);
        let reservation = FramePresentationReservation::Fixed(PresentationTarget {
            sequence: 1,
            presentation_time,
            submit_not_before: MonotonicTimestampNs::new(0),
            render_start_deadline: MonotonicTimestampNs::new(0),
            refresh_interval: Duration::from_nanos(100),
            reason: PresentationTargetReason::Normal,
            clock_generation: 1,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: PrimaryRefreshClaim {
                sequence: 1,
                presentation_time,
                clock_generation: 1,
            },
            selection_evidence: Default::default(),
        });
        let window = KmsSubmitWindow::try_new(100, 0, 10, 20).unwrap();
        assert_eq!(
            worker_fence_deadline(reservation, KmsPresentationTiming::Fixed(window)),
            Some(80)
        );
        let FramePresentationReservation::Fixed(mut bound) = reservation else { unreachable!() };
        bound.selection_evidence.binding = true;
        let bound = FramePresentationReservation::Fixed(bound);
        let timing = KmsPresentationTiming::Fixed(window);
        assert_eq!(adaptive_worker_fence_deadline(bound, timing, 1, None), Some(80));
        assert_eq!(adaptive_worker_fence_deadline(bound, timing, 1, Some(69)), Some(80));
        assert_eq!(adaptive_worker_fence_deadline(bound, timing, 1, Some(70)), Some(70));
        assert_eq!(adaptive_worker_fence_deadline(bound, timing, 70, Some(90)), Some(80));
        assert_eq!(adaptive_worker_fence_deadline(bound, timing, 80, Some(90)), None);
        let stale = KmsSubmitWindow::try_new(200, 0, 10, 20).unwrap();
        assert_eq!(
            worker_fence_deadline(reservation, KmsPresentationTiming::Fixed(stale)),
            None
        );
        assert_eq!(
            worker_fence_deadline(reservation, KmsPresentationTiming::variable(0)),
            None
        );
    }

    #[test]
    fn worker_fence_deadline_uses_vrr_preference_not_service_deadline() {
        let opportunity = PresentationOpportunity::new(
            PresentationOpportunityId::new(1, 1),
            PresentationTiming::VrrWindow {
                anchor: MonotonicTimestampNs::new(10),
                earliest_present: MonotonicTimestampNs::new(20),
                presentation_not_before: None,
                preferred_present: MonotonicTimestampNs::new(30),
                service_deadline: Some(MonotonicTimestampNs::new(80)),
                shortest_interval: Duration::from_nanos(10),
                longest_interval: None,
            },
        );
        let reservation = FramePresentationReservation::Variable(
            VariablePresentationReservation::try_new(
                opportunity,
                PresentationTargetReason::ReactiveDouble,
            )
            .unwrap(),
        );
        assert_eq!(
            worker_fence_deadline(reservation, KmsPresentationTiming::variable(20)),
            Some(30)
        );
        assert_eq!(adaptive_worker_fence_deadline(reservation, KmsPresentationTiming::variable(20), 1, Some(90)), Some(30));
        assert_eq!(
            worker_fence_deadline(
                reservation,
                KmsPresentationTiming::Fixed(KmsSubmitWindow::try_new(100, 0, 10, 20).unwrap())
            ),
            None
        );
    }
}
