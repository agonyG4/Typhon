use super::*;

impl AtomicOutputSwapchain {
    pub(crate) fn complete_pageflip(
        &mut self,
        token: PageFlipToken,
        pool_generation: u64,
    ) -> io::Result<CompletedOutputFrame> {
        if self.is_poisoned() {
            return Err(io::Error::other(
                "fatal output quarantine blocks pageflip completion",
            ));
        }
        if pool_generation != self.pool_generation {
            return Err(io::Error::other("stale output pool generation pageflip"));
        }
        let pending = self
            .pending
            .as_ref()
            .ok_or_else(|| io::Error::other("pageflip arrived without a pending output frame"))?;
        if pending.frame.pool_generation != pool_generation || pending.token != token {
            return Err(io::Error::other("mismatched output pageflip token"));
        }
        let pending = self.pending.take().expect("pending was checked above");
        let old_current = self.current;
        self.current = pending.frame.slot;
        self.current_framebuffer_id = Some(pending.frame.framebuffer_id);
        self.last_completed_primary_anchor = Some(O1PredecessorAnchor {
            frame_id: pending.frame.id,
            transaction_id: pending.frame.transaction_id,
            token: pending.token,
            pool_generation: pending.frame.pool_generation,
        });
        self.presentation_serial = self
            .presentation_serial
            .checked_add(1)
            .ok_or_else(|| io::Error::other("output presentation serial overflow"))?;
        Ok(CompletedOutputFrame {
            submit_started_at: pending.submit_started_at,
            submit_returned_at: pending.submit_returned_at,
            frame: pending.frame,
            worker_queued_at: pending.worker_queued_at,
            old_current,
            new_current: self.current,
            presentation_serial: self.presentation_serial,
        })
    }

    /// Record the phase actually consumed by the primary pageflip.  The
    /// planned claim remains immutable on the frame; a late physical pageflip
    /// can therefore invalidate a successor without silently retargeting it.
    pub(crate) fn note_physical_primary_presentation(
        &mut self,
        claim: PrimaryRefreshClaim,
    ) -> io::Result<()> {
        match self.revalidate_physical_primary_presentation(claim) {
            PhysicalPrimaryClaimRevalidation::Valid => {
                self.last_presented_primary_claim = Some(claim);
                self.last_presented_primary_anchor = self
                    .last_completed_primary_anchor
                    .take()
                    .map(|anchor| (anchor, claim));
                Ok(())
            }
            PhysicalPrimaryClaimRevalidation::OvertakesReady { .. }
            | PhysicalPrimaryClaimRevalidation::OvertakesWorkerQueued { .. } => Err(
                io::Error::other("physical primary claim overtakes a future primary owner"),
            ),
            PhysicalPrimaryClaimRevalidation::Fatal(violation) => Err(io::Error::other(format!(
                "physical primary claim violation: {violation:?}"
            ))),
        }
    }

    pub(crate) fn revalidate_physical_primary_presentation(
        &self,
        claim: PrimaryRefreshClaim,
    ) -> PhysicalPrimaryClaimRevalidation {
        if claim.clock_generation != self.pool_generation {
            return PhysicalPrimaryClaimRevalidation::Fatal(
                PhysicalPrimaryClaimViolation::GenerationMismatch,
            );
        }
        if let Some(last_presented) = self.last_presented_primary_claim
            && !is_strictly_later_claim(last_presented, claim)
        {
            return PhysicalPrimaryClaimRevalidation::Fatal(
                PhysicalPrimaryClaimViolation::Regression,
            );
        }
        if let Some(worker) = &self.worker_queued {
            match worker.frame.reservation {
                FramePresentationReservation::Fixed(target)
                    if !is_strictly_later_claim(claim, target.physical_claim()) =>
                {
                    return PhysicalPrimaryClaimRevalidation::OvertakesWorkerQueued {
                        owner: QueuedOutputFrameIdentitySnapshot {
                            frame: (&worker.frame).into(),
                            token: worker.token,
                        },
                    };
                }
                FramePresentationReservation::Variable(reservation)
                    if !is_strictly_later_opportunity(
                        claim.opportunity_id(),
                        reservation.opportunity().id(),
                    ) =>
                {
                    return PhysicalPrimaryClaimRevalidation::OvertakesWorkerQueued {
                        owner: QueuedOutputFrameIdentitySnapshot {
                            frame: (&worker.frame).into(),
                            token: worker.token,
                        },
                    };
                }
                FramePresentationReservation::Fixed(_)
                | FramePresentationReservation::Variable(_)
                | FramePresentationReservation::DeferredO1(_)
                | FramePresentationReservation::DeferredVrr(_) => {}
            }
        }
        if let Some(ready) = &self.ready {
            match ready.reservation {
                FramePresentationReservation::Fixed(target)
                    if !is_strictly_later_claim(claim, target.physical_claim()) =>
                {
                    return PhysicalPrimaryClaimRevalidation::OvertakesReady {
                        owner: ready.into(),
                    };
                }
                FramePresentationReservation::Variable(reservation)
                    if !is_strictly_later_opportunity(
                        claim.opportunity_id(),
                        reservation.opportunity().id(),
                    ) =>
                {
                    return PhysicalPrimaryClaimRevalidation::OvertakesReady {
                        owner: ready.into(),
                    };
                }
                FramePresentationReservation::Fixed(_)
                | FramePresentationReservation::Variable(_)
                | FramePresentationReservation::DeferredO1(_)
                | FramePresentationReservation::DeferredVrr(_) => {}
            }
        }
        PhysicalPrimaryClaimRevalidation::Valid
    }

    pub(crate) const fn last_presented_primary_claim(&self) -> Option<PrimaryRefreshClaim> {
        self.last_presented_primary_claim
    }

    pub(crate) const fn last_presented_primary_anchor(
        &self,
    ) -> Option<(O1PredecessorAnchor, PrimaryRefreshClaim)> {
        self.last_presented_primary_anchor
    }
}
