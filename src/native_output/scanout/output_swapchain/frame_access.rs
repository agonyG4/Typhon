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

    pub(crate) fn ready_render_fence_is_signaled(&self) -> io::Result<bool> {
        self.ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?
            .render_fence
            .is_signaled_nonblocking()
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
