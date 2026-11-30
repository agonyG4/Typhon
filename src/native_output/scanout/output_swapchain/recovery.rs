use super::*;

impl AtomicOutputSwapchain {
    pub(crate) fn suspend_failed_submission(
        &mut self,
        mut frame: RenderedOutputFrame,
        completion_fence: &mut Option<OwnedFd>,
    ) -> io::Result<()> {
        self.ensure_suspendable()?;
        if self.suspended_slot_id(frame.slot).is_some() {
            return Err(io::Error::other(
                "failed output slot is already owned by suspended output",
            ));
        }
        let suspended_index = self.empty_suspended_slot_index()?;
        let timing_fence = frame.render_fence.take_timing_fd();
        let timing_fence = if timing_fence.is_some() {
            let _ = completion_fence.take();
            timing_fence
        } else {
            completion_fence.take()
        };
        self.suspend_owned_slot(suspended_index, frame.slot, timing_fence, frame);
        Ok(())
    }

    pub(crate) fn atomic_submit_failed(&mut self) -> io::Result<OutputSlotId> {
        if self.quarantine.is_some() {
            return Err(io::Error::other("an output slot is already quarantined"));
        }
        let mut frame = self
            .ready
            .take()
            .ok_or_else(|| io::Error::other("no ready frame exists for failed Atomic submit"))?;
        let timing_fence = frame.render_fence.take_timing_fd();
        let slot = frame.slot;
        self.quarantine_slot(
            slot,
            timing_fence,
            OutputQuarantineReason::AtomicSubmitFailure,
            None,
        )?;
        Ok(slot)
    }

    pub(crate) fn quarantine_rendering(
        &mut self,
        timing_fence: Option<OwnedFd>,
        reason: OutputQuarantineReason,
    ) -> io::Result<OutputSlotId> {
        if self.quarantine.is_some() {
            return Err(io::Error::other("an output slot is already quarantined"));
        }
        let slot = self
            .rendering
            .take()
            .ok_or_else(|| io::Error::other("no rendering slot exists to quarantine"))?;
        self.quarantine_slot(slot, timing_fence, reason, None)?;
        Ok(slot)
    }

    pub(crate) fn suspend_abandon_ready(&mut self) -> io::Result<bool> {
        self.ensure_suspendable()?;
        if self.ready.is_none() {
            return Ok(false);
        }
        self.validate_suspend_abandon_ready()?;
        let ready = self.ready.as_ref().expect("ready frame was preflighted");
        let slot = ready.slot;
        let suspended_index = self.empty_suspended_slot_index()?;
        let mut frame = self.ready.take().expect("ready was observed above");
        let timing_fence = frame.render_fence.take_timing_fd();
        self.suspend_owned_slot(suspended_index, slot, timing_fence, frame);
        Ok(true)
    }

    pub(crate) fn validate_suspend_abandon_ready(&self) -> io::Result<()> {
        self.ensure_suspendable()?;
        let ready = self.ready.as_ref().ok_or_else(|| {
            io::Error::other("no ready frame exists for reconfiguration retirement")
        })?;
        if self.suspended_slot_id(ready.slot).is_some() {
            return Err(io::Error::other(
                "output slot is already owned by suspended output",
            ));
        }
        self.empty_suspended_slot_index()?;
        Ok(())
    }

    pub(crate) fn suspend_abandon_worker_queued(
        &mut self,
        token: PageFlipToken,
    ) -> io::Result<bool> {
        let mut no_completion_fence = None;
        self.suspend_abandon_worker_queued_with_completion_fence(token, &mut no_completion_fence)
    }

    pub(crate) fn suspend_abandon_worker_queued_with_completion_fence(
        &mut self,
        token: PageFlipToken,
        completion_fence: &mut Option<OwnedFd>,
    ) -> io::Result<bool> {
        self.ensure_suspendable()?;
        let Some(queued) = self.worker_queued.as_ref() else {
            return Ok(false);
        };
        if queued.token != token {
            return Err(io::Error::other(
                "suspended worker output token does not match queued ownership",
            ));
        }
        if self.suspended_slot_id(queued.frame.slot).is_some() {
            return Err(io::Error::other(
                "output slot is already owned by suspended output",
            ));
        }
        let suspended_index = self.empty_suspended_slot_index()?;
        let mut queued = self
            .worker_queued
            .take()
            .expect("worker was observed above");
        let timing_fence = queued.frame.render_fence.take_timing_fd();
        let timing_fence = if timing_fence.is_some() {
            let _ = completion_fence.take();
            timing_fence
        } else {
            completion_fence.take()
        };
        self.suspend_owned_slot(
            suspended_index,
            queued.frame.slot,
            timing_fence,
            queued.frame,
        );
        Ok(true)
    }

    pub(crate) fn restore_worker_queued_submission_fence(
        &mut self,
        token: PageFlipToken,
        submission_fence: &mut Option<OwnedFd>,
    ) -> io::Result<()> {
        let queued = self
            .worker_queued
            .as_mut()
            .ok_or_else(|| io::Error::other("worker fence returned without queued output"))?;
        if queued.token != token {
            return Err(io::Error::other(
                "returned worker fence token mismatches queued output",
            ));
        }
        queued
            .frame
            .render_fence
            .restore_submission_fd(submission_fence)
    }

    /// Move all rendered frames that cannot participate in the next session
    /// generation into bounded suspend ownership in one preflighted operation.
    pub(crate) fn suspend_abandon_future_frames(&mut self) -> io::Result<()> {
        self.ensure_suspendable()?;
        let required =
            usize::from(self.worker_queued.is_some()) + usize::from(self.ready.is_some());
        let available = self
            .suspended
            .iter()
            .filter(|entry| entry.is_none())
            .count();
        if available < required {
            return Err(io::Error::other(
                "suspended output ownership exceeds explicit pool capacity",
            ));
        }
        if let Some(token) = self.worker_queued_token() {
            self.suspend_abandon_worker_queued(token)?;
        }
        if self.ready.is_some() {
            self.suspend_abandon_ready()?;
        }
        Ok(())
    }

    pub(crate) fn suspended_fences_signaled(&self) -> io::Result<bool> {
        self.suspended
            .iter()
            .flatten()
            .try_fold(true, |all_signaled, suspended| {
                let signaled = self.suspended_slot_fence_signaled(suspended)?;
                Ok(all_signaled && signaled)
            })
    }

    pub(crate) fn recover_suspended_frames_if_signaled(
        &mut self,
        mut retire_frame: impl FnMut(RenderedOutputFrame),
    ) -> io::Result<bool> {
        if !self.has_suspended_ownership() || !self.suspended_fences_signaled()? {
            return Ok(false);
        }
        while let Some(frame) = self.take_suspended_frame() {
            retire_frame(frame);
        }
        self.recover_suspended_slot(true)?;
        Ok(true)
    }

    pub(crate) fn pending_fence_signaled(&self) -> io::Result<bool> {
        let Some(pending) = self.pending.as_ref() else {
            return Ok(true);
        };
        if let Some(timing_fence) = pending.frame.render_fence.timing_fd() {
            return poll_completion_fd(
                timing_fence.as_raw_fd(),
                "pending output render fence reported poll failure",
            );
        }
        if let Some(out_fence) = pending.out_fence.as_ref() {
            return poll_completion_fd(
                out_fence.as_raw_fd(),
                "pending output KMS out-fence reported poll failure",
            );
        }
        Err(io::Error::other(
            "pending output frame has no completion proof",
        ))
    }

    pub(crate) fn pending_fence_fd(&self) -> io::Result<Option<RawFd>> {
        if self.pending_fence_signaled()? {
            return Ok(None);
        }
        Ok(self.pending.as_ref().and_then(|pending| {
            pending
                .frame
                .render_fence
                .timing_fd()
                .map(AsRawFd::as_raw_fd)
                .or_else(|| pending.out_fence.as_ref().map(AsRawFd::as_raw_fd))
        }))
    }

    pub(crate) fn suspended_fence_fd(&self) -> io::Result<Option<RawFd>> {
        for suspended in self.suspended.iter().flatten() {
            if !self.suspended_slot_fence_signaled(suspended)? {
                return Ok(suspended
                    .timing_fence
                    .as_ref()
                    .map(AsRawFd::as_raw_fd)
                    .or_else(|| {
                        suspended
                            .abandoned_frame
                            .as_ref()
                            .and_then(|frame| frame.render_fence.readiness_fd())
                            .map(AsRawFd::as_raw_fd)
                    }));
            }
        }
        self.pending_fence_fd()
    }

    pub(crate) fn has_suspended_frame(&self) -> bool {
        self.suspended
            .iter()
            .flatten()
            .any(|suspended| suspended.abandoned_frame.is_some())
    }

    pub(crate) fn contains_suspended_frame(&self, expected: OutputFrameIdentitySnapshot) -> bool {
        self.suspended.iter().flatten().any(|suspended| {
            suspended
                .abandoned_frame
                .as_ref()
                .is_some_and(|frame| OutputFrameIdentitySnapshot::from(frame) == expected)
        })
    }

    pub(crate) fn retire_pending_after_recovery(&mut self) -> Option<RenderedOutputFrame> {
        self.pending.take().map(|submitted| submitted.frame)
    }

    pub(crate) fn take_suspended_frame(&mut self) -> Option<RenderedOutputFrame> {
        self.suspended
            .iter_mut()
            .flatten()
            .find_map(|suspended| suspended.abandoned_frame.take())
    }

    pub(crate) fn rebind_pool_generation(&mut self, pool_generation: u64) -> io::Result<()> {
        if self.worker_queued.is_some()
            || self.pending.is_some()
            || self.ready.is_some()
            || self.rendering.is_some()
            || self.quarantine.is_some()
            || self.has_suspended_ownership()
        {
            return Err(io::Error::other(
                "output pool generation cannot change while a non-current slot is owned",
            ));
        }
        self.pool_generation = pool_generation;
        self.last_presented_primary_claim = None;
        self.last_presented_primary_anchor = None;
        self.last_completed_primary_anchor = None;
        Ok(())
    }

    pub(crate) fn recover_suspended_slot(&mut self, fence_signaled: bool) -> io::Result<()> {
        if self.quarantine.is_some() {
            return Err(io::Error::other(
                "fatal output quarantine cannot recover to normal operation",
            ));
        }
        if !fence_signaled || !self.suspended_fences_signaled()? {
            return Err(io::Error::other(
                "suspended output slot render fence is not signaled",
            ));
        }
        if self
            .suspended
            .iter()
            .flatten()
            .any(|suspended| suspended.abandoned_frame.is_some())
        {
            return Err(io::Error::other(
                "suspended output frame release ownership has not been retired",
            ));
        }
        for suspended in &mut self.suspended {
            *suspended = None;
        }
        Ok(())
    }
}
