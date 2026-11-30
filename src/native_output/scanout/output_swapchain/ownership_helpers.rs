use super::*;

impl AtomicOutputSwapchain {
    pub(super) fn quarantine_slot(
        &mut self,
        slot: OutputSlotId,
        timing_fence: Option<OwnedFd>,
        reason: OutputQuarantineReason,
        abandoned_frame: Option<RenderedOutputFrame>,
    ) -> io::Result<()> {
        if self.quarantine.is_some() {
            return Err(io::Error::other("an output slot is already quarantined"));
        }
        if self.suspended_slot_id(slot).is_some() {
            return Err(io::Error::other(
                "output slot is already owned by suspended output",
            ));
        }
        self.quarantine = Some(QuarantinedOutputSlot {
            slot,
            pool_generation: self.pool_generation,
            timing_fence,
            reason,
            abandoned_frame,
        });
        Ok(())
    }

    #[track_caller]
    pub(super) fn ensure_operational(&self) -> io::Result<()> {
        if self.quarantine.is_some() {
            let caller = std::panic::Location::caller();
            return Err(io::Error::other(format!(
                "explicit output swapchain is quarantined and non-renderable at {}:{}",
                caller.file(),
                caller.line(),
            )));
        }
        if self.has_suspended_ownership() {
            return Err(io::Error::other(
                "explicit output swapchain has suspend-owned slots and is non-renderable",
            ));
        }
        Ok(())
    }

    pub(super) fn ensure_suspendable(&self) -> io::Result<()> {
        if self.quarantine.is_some() {
            return Err(io::Error::other(
                "fatal output quarantine blocks session suspension recovery",
            ));
        }
        Ok(())
    }

    pub(super) fn suspend_owned_slot(
        &mut self,
        suspended_index: usize,
        slot: OutputSlotId,
        timing_fence: Option<OwnedFd>,
        frame: RenderedOutputFrame,
    ) {
        assert!(
            self.suspended_slot_id(slot).is_none(),
            "output slot is already owned by suspended output"
        );
        let entry = self
            .suspended
            .get_mut(suspended_index)
            .expect("suspended output ownership index was preflighted");
        assert!(
            entry.is_none(),
            "suspended output ownership slot was preflighted as empty"
        );
        *entry = Some(SuspendedOutputSlot {
            slot,
            pool_generation: self.pool_generation,
            timing_fence,
            abandoned_frame: Some(frame),
        });
    }

    pub(super) fn empty_suspended_slot_index(&self) -> io::Result<usize> {
        self.suspended
            .iter()
            .position(Option::is_none)
            .ok_or_else(|| {
                io::Error::other("suspended output ownership exceeds explicit pool capacity")
            })
    }

    pub(super) fn suspended_slot_id(&self, slot: OutputSlotId) -> Option<OutputSlotId> {
        self.suspended
            .iter()
            .flatten()
            .find(|suspended| suspended.slot == slot)
            .map(|suspended| suspended.slot)
    }

    pub(crate) fn has_suspended_ownership(&self) -> bool {
        self.suspended.iter().any(Option::is_some)
    }

    pub(super) fn suspended_slot_fence_signaled(
        &self,
        suspended: &SuspendedOutputSlot,
    ) -> io::Result<bool> {
        if suspended.timing_fence.is_none() {
            return suspended
                .abandoned_frame
                .as_ref()
                .map_or(Ok(true), |frame| {
                    frame.render_fence.is_signaled_nonblocking()
                });
        }
        let fence = suspended.timing_fence.as_ref().expect("checked above");
        poll_completion_fd(
            fence.as_raw_fd(),
            "suspended output render fence reported poll failure",
        )
    }
}
