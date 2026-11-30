use super::*;

impl AtomicOutputSwapchain {
    pub(crate) const fn current(&self) -> OutputSlotId {
        self.current
    }

    pub(crate) const fn contains_slot(&self, slot: OutputSlotId) -> bool {
        self.slots.contains(slot)
    }

    pub(crate) const fn presentation_serial(&self) -> u64 {
        self.presentation_serial
    }

    pub(crate) const fn current_framebuffer_id(&self) -> Option<FramebufferId> {
        self.current_framebuffer_id
    }

    pub(crate) fn set_current_framebuffer_id(&mut self, framebuffer_id: FramebufferId) {
        self.current_framebuffer_id = Some(framebuffer_id);
    }

    pub(crate) fn pending_slot(&self) -> Option<OutputSlotId> {
        self.pending.as_ref().map(|pending| pending.frame.slot)
    }

    pub(crate) fn worker_queued_slot(&self) -> Option<OutputSlotId> {
        self.worker_queued.as_ref().map(|queued| queued.frame.slot)
    }

    pub(crate) fn worker_queued_token(&self) -> Option<PageFlipToken> {
        self.worker_queued.as_ref().map(|queued| queued.token)
    }

    pub(crate) fn pending_token(&self) -> Option<PageFlipToken> {
        self.pending.as_ref().map(|pending| pending.token)
    }

    pub(crate) fn pending_fixed_target(&self) -> io::Result<Option<PresentationTarget>> {
        Ok(self
            .pending
            .as_ref()
            .and_then(|pending| pending.frame.reservation.fixed_target()))
    }

    pub(crate) fn latest_future_fixed_target(&self) -> io::Result<Option<PresentationTarget>> {
        if let Some(queued) = &self.worker_queued {
            return Ok(queued.frame.reservation.fixed_target());
        }
        self.pending_fixed_target()
    }

    pub(crate) fn deferred_o1_predecessor(&self) -> Option<O1PredecessorAnchor> {
        self.worker_queued
            .as_ref()
            .map(|queued| O1PredecessorAnchor {
                frame_id: queued.frame.id,
                transaction_id: queued.frame.transaction_id,
                token: queued.token,
                pool_generation: queued.frame.pool_generation,
            })
            .or_else(|| {
                self.pending.as_ref().map(|pending| O1PredecessorAnchor {
                    frame_id: pending.frame.id,
                    transaction_id: pending.frame.transaction_id,
                    token: pending.token,
                    pool_generation: pending.frame.pool_generation,
                })
            })
    }

    pub(crate) fn ready_is_deferred_o1(&self) -> bool {
        self.ready
            .as_ref()
            .is_some_and(RenderedOutputFrame::is_deferred_o1)
    }

    pub(crate) fn pending_identity(&self) -> Option<QueuedOutputFrameIdentitySnapshot> {
        self.pending
            .as_ref()
            .map(|pending| QueuedOutputFrameIdentitySnapshot {
                frame: (&pending.frame).into(),
                token: pending.token,
            })
    }

    pub(crate) fn worker_queued_identity(&self) -> Option<QueuedOutputFrameIdentitySnapshot> {
        self.worker_queued
            .as_ref()
            .map(|queued| QueuedOutputFrameIdentitySnapshot {
                frame: (&queued.frame).into(),
                token: queued.token,
            })
    }

    pub(crate) fn ready_identity(&self) -> Option<OutputFrameIdentitySnapshot> {
        self.ready.as_ref().map(Into::into)
    }

    pub(crate) fn ready_render_timestamps(
        &self,
    ) -> Option<(MonotonicTimestampNs, MonotonicTimestampNs)> {
        self.ready
            .as_ref()
            .map(|frame| (frame.composite_started_at, frame.rendered_at))
    }

    pub(crate) fn ready_presentation_timing(&self) -> Option<KmsPresentationTiming> {
        self.ready.as_ref().map(|frame| frame.presentation_timing)
    }
}
