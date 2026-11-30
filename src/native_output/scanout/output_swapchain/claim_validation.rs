use super::*;

impl AtomicOutputSwapchain {
    pub(super) fn validate_worker_queued_frame(
        &self,
        frame: &RenderedOutputFrame,
    ) -> io::Result<()> {
        if self.ready.as_ref().is_some_and(|ready| {
            ready.slot != frame.slot
                || ready.id != frame.id
                || ready.transaction_id != frame.transaction_id
                || ready.pool_generation != frame.pool_generation
                || ready.reservation != frame.reservation
        }) {
            return Err(io::Error::other(
                "worker-queued frame does not match ready ownership",
            ));
        }
        if frame.pool_generation != self.pool_generation
            || frame.slot == self.current
            || self.pending_slot() == Some(frame.slot)
            || self.quarantine_slot_id() == Some(frame.slot)
            || self.rendering == Some(frame.slot)
        {
            return Err(io::Error::other(
                "worker-queued frame identity aliases another output owner",
            ));
        }
        self.validate_ready_frame_for_submission(frame)
    }

    pub(super) fn validate_ready_frame_for_submission(
        &self,
        frame: &RenderedOutputFrame,
    ) -> io::Result<()> {
        frame.validate_presentation_domain()?;
        if frame.reservation.is_unbound() {
            return Err(io::Error::other(
                "deferred O1 frame cannot be submitted before physical opportunity binding",
            ));
        }
        self.validate_later_primary_reservation(frame.reservation)
    }

    pub(super) fn validate_later_primary_target(
        &self,
        target: PresentationTarget,
    ) -> io::Result<()> {
        self.validate_target_claim(target)?;
        self.validate_later_primary_reservation(FramePresentationReservation::Fixed(target))
    }

    pub(super) fn validate_later_primary_reservation(
        &self,
        reservation: FramePresentationReservation,
    ) -> io::Result<()> {
        if let Some(id) = reservation.physical_opportunity_id()
            && id.clock_generation() != self.pool_generation
        {
            return Err(io::Error::other(
                "output frame belongs to an old presentation generation",
            ));
        }
        if let Some(last_presented) = self.last_presented_primary_claim {
            validate_claim_before_reservation(last_presented, reservation)?;
        }
        if let Some(worker) = &self.worker_queued {
            validate_strictly_later_reservation(worker.frame.reservation, reservation)
        } else if let Some(pending) = &self.pending {
            validate_strictly_later_reservation(pending.frame.reservation, reservation)
        } else {
            Ok(())
        }
    }

    pub(super) fn validate_live_future_primary_claims_diagnostic(
        &self,
    ) -> Result<(), OutputSwapchainInvariantError> {
        let frames = [
            (
                OutputSwapchainRole::KernelSubmitted,
                self.pending.as_ref().map(|pending| &pending.frame),
            ),
            (
                OutputSwapchainRole::WorkerQueued,
                self.worker_queued.as_ref().map(|queued| &queued.frame),
            ),
            (OutputSwapchainRole::Ready, self.ready.as_ref()),
        ];
        let mut previous: Option<(
            OutputSwapchainRole,
            OutputFrameIdentitySnapshot,
            FramePresentationReservation,
        )> = None;
        for (role, maybe_frame) in frames {
            let Some(frame) = maybe_frame else {
                continue;
            };
            let reservation = frame.reservation;
            if reservation.is_unbound() {
                continue;
            }
            let identity = OutputFrameIdentitySnapshot::from(frame);
            if let Some(last_presented) = self.last_presented_primary_claim {
                validate_claim_before_reservation(last_presented, reservation).map_err(
                    |error| OutputSwapchainInvariantError::FutureClaimOrderInvalid {
                        role,
                        identity,
                        cause: error.to_string(),
                    },
                )?;
            }
            if let Some((_, _, earlier)) = previous {
                validate_strictly_later_reservation(earlier, reservation).map_err(|error| {
                    OutputSwapchainInvariantError::FutureClaimOrderInvalid {
                        role,
                        identity,
                        cause: error.to_string(),
                    }
                })?;
            }
            previous = Some((role, identity, reservation));
        }
        Ok(())
    }

    pub(super) fn validate_target_claim(&self, target: PresentationTarget) -> io::Result<()> {
        let claim = target.physical_claim();
        if claim.clock_generation != target.clock_generation {
            return Err(io::Error::other(
                "presentation target claim belongs to another clock generation",
            ));
        }
        if target.is_binding()
            && (claim.sequence != target.sequence
                || claim.presentation_time != target.presentation_time)
        {
            return Err(io::Error::other(
                "reserved presentation target claim does not match its target",
            ));
        }
        Ok(())
    }

    pub(super) fn slot_is_free(&self, slot: OutputSlotId) -> bool {
        slot != self.current
            && self.worker_queued_slot() != Some(slot)
            && self.pending_slot() != Some(slot)
            && self.ready_slot() != Some(slot)
            && self.rendering != Some(slot)
            && self.quarantine_slot_id() != Some(slot)
            && self.suspended_slot_id(slot).is_none()
    }

    pub(crate) fn residency_protection(
        &self,
        slot: OutputSlotId,
    ) -> crate::gpu_residency::OutputSlotProtection {
        if slot == self.current {
            crate::gpu_residency::OutputSlotProtection::ScanoutPinned
        } else if self.slot_is_free(slot) {
            crate::gpu_residency::OutputSlotProtection::FixedPoolReusable
        } else {
            crate::gpu_residency::OutputSlotProtection::SynchronizationPinned
        }
    }
}
