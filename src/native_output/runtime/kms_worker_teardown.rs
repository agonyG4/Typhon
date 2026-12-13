use super::super::kms_worker::{
    KmsCommitJob, KmsCommitWorkerHandle, KmsPrimaryUpdate, KmsSubmittedOwnership, KmsWorkerEvent,
    KmsWorkerFatalJob,
};
use super::kms_worker::{FatalWorkerJobHandler, UncertainJobRetention};
use super::*;
use oblivion_one::native::kms::RestorationOutcome;

#[derive(Debug, Clone, Copy)]
pub(super) struct SubmittedWorkerPacingState {
    token: PageFlipToken,
}

impl SubmittedWorkerPacingState {
    #[cfg(test)]
    pub(super) const fn new(token: PageFlipToken) -> Self {
        Self { token }
    }
}

pub(super) fn retain_complete_submitted_ownership(
    ownership: KmsSubmittedOwnership,
    emergency_ownership: &mut Vec<KmsSubmittedOwnership>,
) {
    emergency_ownership.push(ownership);
}

pub(super) fn retire_stale_submitted_completion(
    ownership: KmsSubmittedOwnership,
    current_output_epoch: crate::native_output::OutputEpochId,
) -> Result<(), KmsSubmittedOwnership> {
    if ownership.job.output_epoch == current_output_epoch {
        return Err(ownership);
    }
    // Epoch publication proves that the old physical pipeline has already
    // been replaced. The worker transport owner is now stale and may release
    // its fence and scanout lease without publishing into the current output.
    drop(ownership);
    Ok(())
}

pub(super) fn retain_uncertain_job_with_suspension(
    job: KmsCommitJob,
    suspended_jobs: &mut Vec<KmsCommitJob>,
    emergency_jobs: &mut Vec<KmsCommitJob>,
) -> NativeResult<UncertainJobRetention> {
    if matches!(job.kind, AtomicCommitKind::DirectPrimary { .. }) {
        emergency_jobs.push(job);
        return Ok(UncertainJobRetention::EmergencyQuarantined);
    }
    suspended_jobs.push(job);
    Ok(UncertainJobRetention::Suspended)
}

impl FatalWorkerJobHandler for NativeRuntime {
    fn retain_uncertain_worker_job(
        &mut self,
        job: KmsCommitJob,
    ) -> NativeResult<UncertainJobRetention> {
        NativeRuntime::retain_uncertain_worker_job(self, job)
    }

    fn fail_known_worker_job(&mut self, job: KmsCommitJob) -> NativeResult<()> {
        self.fail_known_worker_job_impl(job)
    }

    fn drop_known_worker_job(&mut self, job: KmsCommitJob) -> NativeResult<()> {
        NativeRuntime::drop_queued_worker_job(self, job)
    }
}

pub(super) const fn classify_kms_teardown_safety(
    proof: Option<KmsSafeBoundary>,
) -> KmsTeardownSafety {
    KmsTeardownSafety::from_proof(proof)
}

pub(super) const fn proof_from_restoration(outcome: RestorationOutcome) -> Option<KmsSafeBoundary> {
    match outcome {
        RestorationOutcome::Exact | RestorationOutcome::AlreadyRestored => {
            Some(KmsSafeBoundary::Restored)
        }
        RestorationOutcome::SafeDisable => Some(KmsSafeBoundary::TargetDestroyed),
        RestorationOutcome::Unavailable => None,
    }
}

pub(super) fn record_forced_shutdown_inflight(
    runtime: &mut NativeRuntime,
    inflight: super::super::kms_worker::WorkerInFlight,
) -> bool {
    let pacing_cleared = if let Some(ticket) = inflight.pacing_ticket {
        runtime
            .head
            .frame_pacing
            .cancel_worker_submission(Some(ticket))
            || runtime
                .head
                .frame_pacing
                .abandon_pending_submission(inflight.token.get())
    } else {
        runtime
            .head
            .frame_pacing
            .abandon_pending_submission(inflight.token.get())
    };
    runtime.head.forced_shutdown_inflight = Some(inflight);
    runtime.head.forced_shutdown_pacing_settled = pacing_cleared
        .then_some(inflight.pacing_ticket)
        .flatten()
        .map(|ticket| (inflight.token, ticket));
    pacing_cleared
}

pub(crate) fn settle_returned_worker_pacing(
    frame_pacing: &mut NativeFramePacing,
    ticket: Option<WorkerPacingTicket>,
) -> NativeResult<()> {
    if frame_pacing.cancel_worker_submission(ticket) {
        Ok(())
    } else {
        Err(io::Error::other("worker pacing reservation does not match queued state").into())
    }
}

pub(super) fn settle_uncertain_worker_pacing(
    frame_pacing: &mut NativeFramePacing,
    ticket: Option<WorkerPacingTicket>,
) -> NativeResult<()> {
    if frame_pacing.abandon_worker_submission(ticket) {
        Ok(())
    } else {
        Err(
            io::Error::other("uncertain worker pacing reservation does not match queued state")
                .into(),
        )
    }
}

pub(crate) fn settle_submitted_worker_pacing(
    frame_pacing: &mut NativeFramePacing,
    ticket: Option<WorkerPacingTicket>,
    token: u64,
    now_ns: u64,
    pacing_mode: NativeOutputPacingMode,
) -> NativeResult<()> {
    frame_pacing
        .note_worker_submit_exact(ticket, token, now_ns, pacing_mode)
        .map_err(io::Error::other)?;
    if ticket.is_some() && !frame_pacing.abandon_pending_submission(token) {
        return Err(
            io::Error::other("worker pacing submission does not match pending token").into(),
        );
    }
    Ok(())
}

impl NativeRuntime {
    pub(super) fn acknowledge_submitted_worker_pacing(
        &mut self,
        ownership: &KmsSubmittedOwnership,
    ) -> NativeResult<Option<SubmittedWorkerPacingState>> {
        if !ownership.job.kind.is_primary() {
            if ownership.job.pacing_ticket.is_some() {
                let error = io::Error::other(
                    "plane-only worker submission unexpectedly carried pacing ownership",
                );
                if let Some(ticket) = ownership.job.pacing_ticket
                    && !self
                        .head
                        .frame_pacing
                        .abandon_worker_submission(Some(ticket))
                {
                    return Err(io::Error::other(format!(
                        "{error}; exact worker pacing reservation {} could not be abandoned",
                        ticket.reservation_id().get()
                    ))
                    .into());
                }
                return Err(error.into());
            }
            return Ok(None);
        }
        let Some(ticket) = ownership.job.pacing_ticket else {
            return Ok(None);
        };
        let pacing_mode = match ownership
            .job
            .owners
            .primary()
            .map(|owner| owner.transaction.pacing_mode())
        {
            Some(pacing_mode) => pacing_mode,
            None => {
                let error = io::Error::other("submitted worker job has no primary pacing owner");
                if !self
                    .head
                    .frame_pacing
                    .abandon_worker_submission(Some(ticket))
                {
                    return Err(io::Error::other(format!(
                        "{error}; exact worker pacing reservation {} could not be abandoned",
                        ticket.reservation_id().get()
                    ))
                    .into());
                }
                return Err(error.into());
            }
        };
        let token = ownership.job.token;
        self.head
            .frame_pacing
            .note_worker_submit_exact(
                Some(ticket),
                token.get(),
                ownership.submit_returned_at.get(),
                pacing_mode,
            )
            .map_err(io::Error::other)?;
        if let Some(worker) = self.head.kms_commit_worker.as_ref() {
            worker.record_worker_pacing_submit_confirmed();
        }
        Ok(Some(SubmittedWorkerPacingState { token }))
    }

    pub(super) fn finish_submitted_worker_pacing(
        frame_pacing: &mut NativeFramePacing,
        pacing: Option<SubmittedWorkerPacingState>,
        result: NativeResult<()>,
    ) -> NativeResult<()> {
        let Err(error) = result else {
            return Ok(());
        };
        let Some(pacing) = pacing else {
            return Err(error);
        };
        if frame_pacing.abandon_pending_submission(pacing.token.get()) {
            return Err(error);
        }
        Err(io::Error::other(format!(
            "submitted worker integration failed ({error}); exact pacing pending token {} could not be abandoned",
            pacing.token.get()
        ))
        .into())
    }

    pub(super) fn quarantine_submitted_after_pacing_error(
        &mut self,
        ownership: KmsSubmittedOwnership,
        error: Box<dyn std::error::Error>,
    ) -> NativeResult<()> {
        match self.quarantine_submitted_ownership(ownership) {
            Ok(()) => Err(error),
            Err(quarantine_error) => Err(io::Error::other(format!(
                "submitted worker pacing acknowledgement failed ({error}); physical ownership quarantine failed: {quarantine_error}"
            ))
            .into()),
        }
    }

    fn restore_pre_submit_worker_fence(&mut self, job: &mut KmsCommitJob) -> NativeResult<()> {
        if !matches!(job.kind, AtomicCommitKind::CompositedPrimary { .. }) {
            return Ok(());
        }
        match &mut job.primary {
            KmsPrimaryUpdate::Framebuffer { in_fence, .. } => self
                .head
                .scanout
                .restore_worker_queued_submission_fence(job.token, in_fence)
                .map_err(Into::into),
            KmsPrimaryUpdate::Unchanged => Ok(()),
        }
    }

    fn retain_returned_worker_job(&mut self, mut job: KmsCommitJob) -> NativeResult<()> {
        let pacing_result =
            settle_returned_worker_pacing(&mut self.head.frame_pacing, job.pacing_ticket);
        let fence_result = self.restore_pre_submit_worker_fence(&mut job);
        if let Err(error) = pacing_result {
            self.head.emergency_quarantined_worker_jobs.push(job);
            return Err(error);
        }
        if let Err(error) = fence_result {
            self.head.emergency_quarantined_worker_jobs.push(job);
            return Err(error);
        }
        self.head.worker_quarantine.jobs.push(job);
        Ok(())
    }

    fn settle_submitted_worker_pacing_after_join(
        &mut self,
        ownership: &KmsSubmittedOwnership,
    ) -> NativeResult<()> {
        let Some(ticket) = ownership.job.pacing_ticket else {
            return Ok(());
        };
        if self.head.forced_shutdown_pacing_settled == Some((ownership.job.token, ticket)) {
            return Ok(());
        }
        let pacing_mode = ownership
            .job
            .owners
            .primary()
            .map(|owner| owner.transaction.pacing_mode())
            .ok_or_else(|| io::Error::other("submitted worker job has no primary pacing owner"))?;
        settle_submitted_worker_pacing(
            &mut self.head.frame_pacing,
            Some(ticket),
            ownership.job.token.get(),
            ownership.submit_returned_at.get(),
            pacing_mode,
        )
    }

    fn quarantine_submitted_worker_ownership_after_join(
        &mut self,
        ownership: KmsSubmittedOwnership,
    ) -> NativeResult<()> {
        let pacing_result = self.settle_submitted_worker_pacing_after_join(&ownership);
        let quarantine_result = self.quarantine_submitted_ownership(ownership);
        pacing_result.and(quarantine_result)
    }

    pub(super) fn process_kms_worker_event_after_join_safely(
        &mut self,
        event: KmsWorkerEvent,
    ) -> NativeResult<()> {
        match event {
            KmsWorkerEvent::Submitted { ownership } => {
                self.quarantine_submitted_worker_ownership_after_join(ownership)
            }
            KmsWorkerEvent::TestRejected { job, .. }
            | KmsWorkerEvent::SubmitRejected { job, .. }
            | KmsWorkerEvent::BusyExhausted { job, .. }
            | KmsWorkerEvent::ValidationBaseInvalidated { job, .. } => {
                self.retain_returned_worker_job(job)
            }
            KmsWorkerEvent::Quiesced {
                returned_jobs,
                returned_sidecar,
            } => {
                let mut first_error = None;
                for job in returned_jobs {
                    if let Err(error) = self.retain_returned_worker_job(job)
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                }
                self.head
                    .worker_quarantine
                    .cursor_sidecars
                    .extend(returned_sidecar);
                first_error.map_or(Ok(()), Err)
            }
            KmsWorkerEvent::Fatal { .. }
            | KmsWorkerEvent::BusyDeferred { .. }
            | KmsWorkerEvent::PageflipTimeout { .. }
            | KmsWorkerEvent::CursorSidecarReturned { .. } => Ok(()),
        }
    }

    fn destroy_kms_target(&mut self) -> NativeResult<Option<KmsSafeBoundary>> {
        if !self.session.permits_output() {
            return Ok(None);
        }
        if self.head.kms_commit_worker.is_some() {
            return Err(io::Error::other(
                "cannot destroy KMS target while commit worker is running",
            )
            .into());
        }
        if let Some(token) = self.drm_reactor_token.take() {
            self.event_loop.unregister(token)?;
        }
        if let Some(token) = self.head.output_render_fence_token.take() {
            self.event_loop.unregister(token)?;
        }
        if !self.head.scanout_destroyed {
            self.head.scanout.disarm_drm_cleanup();
        }
        if let Some(mut cursor) = self.head.atomic_cursor.take() {
            cursor.disarm_drm_cleanup();
        }
        if let Some(mut cursor) = self.head.legacy_cursor.take() {
            cursor.disarm_drm_cleanup();
        }
        if !self.head.scanout_destroyed {
            // SAFETY: worker termination has already completed. DRM cleanup
            // is disarmed before dropping scanout resources, and the target
            // fd is closed immediately afterward as the destruction proof.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.head.scanout) };
            self.head.scanout_destroyed = true;
        }
        self.head.kms_backend.disarm_drm_io();
        Ok(self
            .kms
            .destroy_target()
            .map(|_| KmsSafeBoundary::TargetDestroyed))
    }

    pub(super) fn try_preserve_greeter_scanout(&mut self)->NativeResult<bool>{
        if !self.server.greeter_mode() || !self.server.greeter_completed() || self.head.kms_teardown_safety_established ||
            !self.session.permits_output() || self.parked_head_count()!=0 ||
            self.head.kms_commit_worker.is_some() || self.head.scanout_destroyed ||
            self.head.scanout.page_flip_pending() || self.head.forced_shutdown_inflight.is_some() ||
            self.head.modern_color.is_some() || !self.head.worker_quarantine.color_pins.is_empty() ||
            self.head.kms_backend.atomic().is_none(){
            return Ok(false);
        }
        let Some(attempt)=crate::greeter_session::handoff_authorization() else{return Ok(false);};
        self.quiesce_render_worker_for_teardown()?;
        let mut black=crate::native_output::scanout::HandoffBlackBuffer::create(
            self.kms.file(),self.head.target.width,self.head.target.height,self.head.scanout.scanout_format(),
            self.head.scanout.handoff_format_modifier())?;
        let id=FramebufferId::new(black.framebuffer()).ok_or_else(||io::Error::other("handoff FB ID is zero"))?;
        let backend=self.head.kms_backend.atomic().ok_or_else(||io::Error::other("handoff requires atomic KMS"))?;
        backend.commit_handoff_black(id)?;
        // From this point the greeter framebuffer is detached. If CLOSEFB
        // fails, restore before dropping this still-active private buffer.
        if let Err(error)=black.close_preserving_scanout(){
            let _=self.head.kms_backend.restore();
            return Err(error.into());
        }
        self.head.kms_backend.disarm_drm_io();
        self.head.kms_teardown_safety_established=true;
        self.head.kms_teardown_safety=classify_kms_teardown_safety(Some(KmsSafeBoundary::HandoffBlack));
        eprintln!("astrea-handoff event=black_preserved attempt={attempt} width={} height={} format={:#x} monotonic_ns={}",
            self.head.target.width,self.head.target.height,self.head.scanout.scanout_format(),monotonic_now_ns().unwrap_or_default());
        Ok(true)
    }

    pub(super) fn establish_kms_teardown_safety(&mut self) -> KmsTeardownSafety {
        if self.head.kms_teardown_safety_established {
            return self.head.kms_teardown_safety;
        }
        self.head.kms_teardown_safety_established = true;
        let proof = if let Some(lifecycle)=self.head.modern_color.as_mut(){
            if self.session.permits_output()
                && self.head.worker_quarantine.color_pins.iter().all(|program|lifecycle.owns_batch(program.batch())){
                use oblivion_one::native::kms::color_lifecycle::ModernRestorePolicy;
                match lifecycle.finish(ModernRestorePolicy::SafeDisable){
                    Ok(outcome @ RestorationOutcome::SafeDisable)=>{
                        self.head.worker_quarantine.color_pins.clear();
                        self.head.kms_backend.disarm_drm_io();
                        // The explicit blocking modern boundary has detached
                        // the selected primary and admitted overlays.
                        proof_from_restoration(outcome)
                    }
                    Ok(_)=>None,
                    Err(error)=>{self.termination.record_cleanup_error(&error);None}
                }
            }else{None}
        } else if !self.head.worker_quarantine.color_pins.is_empty() {
            // Legacy restore/destroy is not a proven modern-color boundary.
            None
        } else if self.session.permits_output() {
            match self.head.kms_backend.restore() {
                Ok(outcome) => {
                    eprintln!("native KMS teardown reached a safe boundary: {outcome:?}");
                    proof_from_restoration(outcome)
                }
                Err(error) => {
                    self.termination.record_cleanup_error(&error);
                    eprintln!(
                        "native KMS restore could not prove a safe boundary; attempting explicit target destruction: {error}"
                    );
                    NativeSessionIo::observe(self, NativeIoOperation::KmsTargetDestroy);
                    match self.destroy_kms_target() {
                        Ok(proof) => proof,
                        Err(error) => {
                            self.termination.record_cleanup_error(error.as_ref());
                            eprintln!(
                                "native KMS target destruction could not prove a safe boundary; retaining ownership: {error}"
                            );
                            None
                        }
                    }
                }
            }
        } else {
            None
        };
        let safety = classify_kms_teardown_safety(proof);
        self.head.kms_teardown_safety = safety;
        if !safety.permits_release() {
            if !self.head.scanout_destroyed {
                self.head.scanout.retain_direct_for_unproven_teardown();
            }
            self.server.disarm_shutdown_releases();
            if !self.head.scanout_destroyed {
                self.head.scanout.disarm_drm_cleanup();
            }
            self.head.kms_backend.disarm_drm_io();
            if let Some(cursor) = self.head.atomic_cursor.as_mut() {
                cursor.disarm_drm_cleanup();
            }
            if let Some(cursor) = self.head.legacy_cursor.as_mut() {
                cursor.disarm_drm_cleanup();
            }
        }
        safety
    }

    pub(super) fn retain_unproven_teardown_ownership(&mut self) {
        self.server.disarm_shutdown_releases();
        if !self.head.scanout_destroyed {
            self.head.scanout.disarm_drm_cleanup();
        }
        self.head.kms_backend.disarm_drm_io();
        if let Some(cursor) = self.head.atomic_cursor.as_mut() {
            cursor.disarm_drm_cleanup();
        }
        if let Some(cursor) = self.head.legacy_cursor.as_mut() {
            cursor.disarm_drm_cleanup();
        }
        std::mem::forget(std::mem::take(&mut self.head.kms_worker_event_batch));
        std::mem::forget(std::mem::take(&mut self.head.submitted_worker_ownership));
        std::mem::forget(std::mem::take(&mut self.head.worker_quarantine.jobs));
        std::mem::forget(std::mem::take(&mut self.head.worker_quarantine.color_pins));
        std::mem::forget(self.head.modern_color.take());
        std::mem::forget(std::mem::take(
            &mut self.head.worker_quarantine.cursor_sidecars,
        ));
        std::mem::forget(std::mem::take(
            &mut self.head.emergency_quarantined_worker_jobs,
        ));
        std::mem::forget(std::mem::take(
            &mut self.head.emergency_quarantined_submitted_ownership,
        ));
    }

    pub(super) fn defer_fatal_worker_jobs_for_teardown(
        &mut self,
        fatal_jobs: impl IntoIterator<Item = KmsWorkerFatalJob>,
    ) -> NativeResult<()> {
        let mut uncertain_submit = false;
        let mut first_error = None;
        for fatal_job in fatal_jobs {
            if fatal_job.uncertain_submit {
                if let Err(error) = self.retain_uncertain_worker_job(fatal_job.job)
                    && first_error.is_none()
                {
                    first_error = Some(error);
                }
                uncertain_submit = true;
            } else if let Err(error) = self.retain_returned_worker_job(fatal_job.job)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        if uncertain_submit
            && let Err(error) = self.quarantine_after_worker_fatal()
            && first_error.is_none()
        {
            first_error = Some(error);
        }
        first_error.map_or(Ok(()), Err)
    }

    pub(super) fn drain_kms_worker_events_for_teardown(
        &mut self,
        worker: &KmsCommitWorkerHandle,
    ) -> NativeResult<()> {
        let mut first_error = worker
            .drain_eventfd()
            .err()
            .map(|error| Box::new(error) as Box<dyn std::error::Error>);
        let retained = std::mem::take(&mut self.head.kms_worker_event_batch);
        for event in retained.into_iter().chain(worker.drain_events()) {
            let result = match event {
                KmsWorkerEvent::Submitted { ownership } => {
                    self.quarantine_submitted_worker_ownership_after_join(ownership)
                }
                KmsWorkerEvent::TestRejected { job, .. }
                | KmsWorkerEvent::SubmitRejected { job, .. }
                | KmsWorkerEvent::BusyExhausted { job, .. }
                | KmsWorkerEvent::ValidationBaseInvalidated { job, .. } => {
                    self.retain_returned_worker_job(job)
                }
                KmsWorkerEvent::Quiesced {
                    returned_jobs,
                    returned_sidecar,
                } => {
                    let mut returned_job_error = None;
                    for job in returned_jobs {
                        if let Err(error) = self.retain_returned_worker_job(job)
                            && returned_job_error.is_none()
                        {
                            returned_job_error = Some(error);
                        }
                    }
                    self.head
                        .worker_quarantine
                        .cursor_sidecars
                        .extend(returned_sidecar);
                    returned_job_error.map_or(Ok(()), Err)
                }
                KmsWorkerEvent::Fatal { .. }
                | KmsWorkerEvent::BusyDeferred { .. }
                | KmsWorkerEvent::PageflipTimeout { .. }
                | KmsWorkerEvent::CursorSidecarReturned { .. } => Ok(()),
            };
            if let Err(error) = result
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}
