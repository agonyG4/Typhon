use super::*;

impl AtomicOutputSwapchain {
    pub(crate) fn submit_ready(
        &mut self,
        token: PageFlipToken,
        out_fence: Option<OwnedFd>,
    ) -> io::Result<()> {
        self.submit_ready_timed(
            token,
            out_fence,
            MonotonicTimestampNs::new(0),
            MonotonicTimestampNs::new(0),
        )
    }

    pub(crate) fn submit_ready_timed(
        &mut self,
        token: PageFlipToken,
        out_fence: Option<OwnedFd>,
        submit_started_at: MonotonicTimestampNs,
        submit_returned_at: MonotonicTimestampNs,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.pending.is_some() {
            return Err(io::Error::other("an output pageflip is already pending"));
        }
        let frame = self.take_ready_for_submission()?;
        self.submission_succeeded(
            frame,
            token,
            out_fence,
            submit_started_at,
            submit_returned_at,
        )
    }

    pub(crate) fn take_ready_for_worker(
        &mut self,
        token: PageFlipToken,
        queued_at: MonotonicTimestampNs,
    ) -> io::Result<(OwnedFd, Option<FrozenCursorPlaneOwner>)> {
        self.ensure_operational()?;
        if self.worker_queued.is_some() {
            return Err(io::Error::other(
                "an output Atomic commit is already owned by the worker",
            ));
        }
        let ready = self
            .ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?;
        if !ready.scene_commit.primary_is_complete()
            && !ready.overlay_plan.as_ref().is_some_and(|plan|
                plan.required_coverage_matches(OutputFrameIdentitySnapshot::from(ready), ready.scene_commit.primary_coverage()))
        {
            return Err(io::Error::other("incomplete READY frame lost required overlay ownership"));
        }
        self.validate_worker_queued_frame(ready)?;
        let mut frame = self
            .ready
            .take()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?;
        let fence = match frame.render_fence.take_submission_fd() {
            Ok(fence) => fence,
            Err(error) => {
                self.ready = Some(frame);
                return Err(error);
            }
        };
        self.worker_queued = Some(WorkerQueuedOutputFrame {
            frame,
            token,
            queued_at,
        });
        // The FD is returned separately so the caller can move it into the
        // cross-thread job while this holder retains all EGL/GBM ownership.
        let owner = self
            .worker_queued
            .as_mut()
            .and_then(|queued| queued.frame.frozen_cursor_plane_owner.take());
        Ok((fence, owner))
    }

    pub(crate) fn worker_queued_cursor_trace_reveal(&self) -> Option<CursorRevealTraceSnapshot> {
        self.worker_queued
            .as_ref()
            .and_then(|queued| queued.frame.frozen_cursor_trace_reveal)
    }

    pub(crate) fn store_worker_queued(
        &mut self,
        queued: WorkerQueuedOutputFrame,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.worker_queued.is_some() {
            return Err(io::Error::other(
                "an output Atomic commit is already owned by the worker",
            ));
        }
        self.validate_worker_queued_frame(&queued.frame)?;
        self.worker_queued = Some(queued);
        Ok(())
    }

    pub(crate) fn promote_worker_queued(
        &mut self,
        token: PageFlipToken,
        out_fence: Option<OwnedFd>,
        submit_started_at: MonotonicTimestampNs,
        submit_returned_at: MonotonicTimestampNs,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.pending.is_some() {
            return Err(io::Error::other(
                "worker success arrived while an output pageflip is already pending",
            ));
        }
        let queued = self
            .worker_queued
            .take()
            .ok_or_else(|| io::Error::other("worker success arrived without queued output"))?;
        if queued.token != token {
            self.worker_queued = Some(queued);
            return Err(io::Error::other(
                "worker success token mismatches queued output",
            ));
        }
        if queued.frame.pool_generation != self.pool_generation {
            self.worker_queued = Some(queued);
            return Err(io::Error::other(
                "worker success output frame belongs to an old pool generation",
            ));
        }
        self.pending = Some(SubmittedOutputFrame {
            frame: queued.frame,
            token,
            worker_queued_at: Some(queued.queued_at),
            submit_started_at,
            submit_returned_at,
            out_fence,
        });
        Ok(())
    }

    pub(crate) fn return_worker_queued_for_replan(
        &mut self,
        token: PageFlipToken,
        submission_fence: &mut Option<OwnedFd>,
        cursor_owner: &mut Option<FrozenCursorPlaneOwner>,
    ) -> io::Result<bool> {
        let Some(queued) = self.worker_queued.as_ref() else {
            return Ok(false);
        };
        let expected_identity = (&queued.frame).into();
        self.validate_worker_queued_for_replan(
            token,
            expected_identity,
            submission_fence.is_some(),
        )?;
        let mut queued = self
            .worker_queued
            .take()
            .expect("worker was observed above");
        if let Err(error) = queued
            .frame
            .render_fence
            .restore_submission_fd(submission_fence)
        {
            self.worker_queued = Some(queued);
            return Err(error);
        }
        queued.frame.frozen_cursor_plane_owner = cursor_owner.take();
        self.ready = Some(queued.frame);
        Ok(true)
    }

    pub(crate) fn validate_worker_queued_for_replan(
        &self,
        token: PageFlipToken,
        expected_identity: OutputFrameIdentitySnapshot,
        submission_fence_available: bool,
    ) -> io::Result<()> {
        if self.quarantine.is_some() {
            return Err(io::Error::other(
                "cannot re-plan an output while a slot is quarantined",
            ));
        }
        if self.ready.is_some() {
            return Err(io::Error::other(
                "cannot return worker output while another frame is ready",
            ));
        }
        let queued = self
            .worker_queued
            .as_ref()
            .ok_or_else(|| io::Error::other("re-planned worker output has no queued owner"))?;
        if queued.token != token {
            return Err(io::Error::other(
                "re-planned worker output token does not match queued ownership",
            ));
        }
        let current_identity: OutputFrameIdentitySnapshot = (&queued.frame).into();
        if current_identity != expected_identity {
            return Err(io::Error::other(
                "re-planned worker output identity does not match queued ownership",
            ));
        }
        if queued.frame.pool_generation != self.pool_generation {
            return Err(io::Error::other(
                "re-planned worker output frame belongs to an old pool generation",
            ));
        }
        if queued.frame.frozen_cursor_plane_owner.is_some() {
            return Err(io::Error::other(
                "re-planned worker output frame already owns a frozen cursor",
            ));
        }
        if !submission_fence_available {
            return Err(io::Error::other(
                "re-planned worker output is missing its input fence",
            ));
        }
        self.ensure_suspendable()?;
        if self.suspended_slot_id(queued.frame.slot).is_some() {
            return Err(io::Error::other(
                "re-planned worker output slot is already suspend-owned",
            ));
        }
        self.empty_suspended_slot_index()?;
        Ok(())
    }

    pub(crate) fn fail_worker_queued(
        &mut self,
        token: PageFlipToken,
    ) -> io::Result<RenderedOutputFrame> {
        let queued = self
            .worker_queued
            .take()
            .ok_or_else(|| io::Error::other("worker failure arrived without queued output"))?;
        if queued.token != token {
            self.worker_queued = Some(queued);
            return Err(io::Error::other(
                "worker failure token mismatches queued output",
            ));
        }
        let mut frame = queued.frame;
        let timing_fence = frame.render_fence.take_timing_fd();
        self.quarantine_slot(
            frame.slot,
            timing_fence,
            OutputQuarantineReason::AtomicSubmitFailure,
            None,
        )?;
        Ok(frame)
    }

    pub(crate) fn take_ready_for_submission(&mut self) -> io::Result<RenderedOutputFrame> {
        self.ensure_operational()?;
        if self.pending.is_some() || self.worker_queued.is_some() {
            return Err(io::Error::other(
                "an output Atomic commit is already owned by the worker or kernel",
            ));
        }
        let ready = self
            .ready
            .as_ref()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?;
        if !ready.scene_commit.primary_is_complete() {
            return Err(io::Error::other("incomplete primary cannot use synchronous submission"));
        }
        self.validate_ready_frame_for_submission(ready)?;
        self.ready
            .take()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))
    }

    pub(crate) fn submission_succeeded(
        &mut self,
        frame: RenderedOutputFrame,
        token: PageFlipToken,
        out_fence: Option<OwnedFd>,
        submit_started_at: MonotonicTimestampNs,
        submit_returned_at: MonotonicTimestampNs,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.pending.is_some()
            || self.worker_queued.is_some()
            || frame.pool_generation != self.pool_generation
        {
            return Err(io::Error::other(
                "submitted output frame does not match available pending ownership",
            ));
        }
        self.validate_ready_frame_for_submission(&frame)?;
        self.pending = Some(SubmittedOutputFrame {
            frame,
            token,
            worker_queued_at: None,
            submit_started_at,
            submit_returned_at,
            out_fence,
        });
        Ok(())
    }

    pub(crate) fn submission_failed(
        &mut self,
        mut frame: RenderedOutputFrame,
    ) -> io::Result<RenderedOutputFrame> {
        if self.quarantine.is_some() {
            return Err(io::Error::other("an output slot is already quarantined"));
        }
        let timing_fence = frame.render_fence.take_timing_fd();
        self.quarantine_slot(
            frame.slot,
            timing_fence,
            OutputQuarantineReason::AtomicSubmitFailure,
            None,
        )?;
        Ok(frame)
    }
}
