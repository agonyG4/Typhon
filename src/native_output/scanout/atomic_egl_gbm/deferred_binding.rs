use super::*;

impl AtomicEglGbmScanout {
    pub(crate) fn bind_ready_deferred_o1(
        &mut self,
        output_transactions: &mut OutputTransactionLedger,
        output_generation: u64,
        bind_at: MonotonicTimestampNs,
    ) -> io::Result<DeferredO1BindingResult> {
        let swapchain = self.swapchain_mut()?;
        Self::bind_ready_deferred_o1_on_swapchain_internal(
            swapchain,
            output_transactions,
            None,
            None,
            output_generation,
            bind_at,
            DeferredO1BindingOrigin::RenderCompletion,
            bind_at,
        )
    }

    pub(crate) fn bind_ready_deferred_o1_after_predecessor_pageflip(
        &mut self,
        output_transactions: &mut OutputTransactionLedger,
        frame_pacing: &mut crate::native_output::pacing::NativeFramePacing,
        frame_scheduler: &mut oblivion_one::native::scheduler::NativeFrameScheduler,
        output_generation: u64,
        bind_at: MonotonicTimestampNs,
        authority_observed_at: MonotonicTimestampNs,
    ) -> io::Result<DeferredO1BindingResult> {
        let swapchain = self.swapchain_mut()?;
        Self::bind_ready_deferred_o1_on_swapchain(
            swapchain,
            output_transactions,
            frame_pacing,
            frame_scheduler,
            output_generation,
            bind_at,
            DeferredO1BindingOrigin::PredecessorPageflip,
            authority_observed_at,
        )
    }

    pub(crate) fn bind_ready_deferred_o1_on_swapchain(
        swapchain: &mut AtomicOutputSwapchain,
        output_transactions: &mut OutputTransactionLedger,
        frame_pacing: &mut crate::native_output::pacing::NativeFramePacing,
        frame_scheduler: &mut oblivion_one::native::scheduler::NativeFrameScheduler,
        output_generation: u64,
        bind_at: MonotonicTimestampNs,
        origin: DeferredO1BindingOrigin,
        authority_observed_at: MonotonicTimestampNs,
    ) -> io::Result<DeferredO1BindingResult> {
        Self::bind_ready_deferred_o1_on_swapchain_internal(
            swapchain,
            output_transactions,
            Some(frame_pacing),
            Some(frame_scheduler),
            output_generation,
            bind_at,
            origin,
            authority_observed_at,
        )
    }

    fn bind_ready_deferred_o1_on_swapchain_internal(
        swapchain: &mut AtomicOutputSwapchain,
        output_transactions: &mut OutputTransactionLedger,
        mut frame_pacing: Option<&mut crate::native_output::pacing::NativeFramePacing>,
        mut frame_scheduler: Option<&mut oblivion_one::native::scheduler::NativeFrameScheduler>,
        output_generation: u64,
        bind_at: MonotonicTimestampNs,
        origin: DeferredO1BindingOrigin,
        authority_observed_at: MonotonicTimestampNs,
    ) -> io::Result<DeferredO1BindingResult> {
        let readiness = swapchain.deferred_o1_binding_readiness(output_generation);
        match readiness {
            DeferredO1BindingReadiness::NotDeferred => {
                return Ok(DeferredO1BindingResult::NotReady);
            }
            DeferredO1BindingReadiness::WaitingForPredecessor => {
                return Ok(DeferredO1BindingResult::WaitingForPredecessor);
            }
            DeferredO1BindingReadiness::Stale(failure) => {
                return Ok(DeferredO1BindingResult::Stale(failure));
            }
            DeferredO1BindingReadiness::Bindable { .. } => {}
        }
        let Some((transaction_id, target, submit_window, advanced_intervals)) =
            swapchain.deferred_o1_binding_candidate_for_readiness(readiness, bind_at)?
        else {
            return Ok(DeferredO1BindingResult::NotReady);
        };
        let before = swapchain
            .ready_identity()
            .ok_or_else(|| io::Error::other("deferred O1 READY disappeared before binding"))?;
        if before.transaction_id != transaction_id
            || !matches!(
                before.reservation,
                FramePresentationReservation::DeferredO1(_)
            )
        {
            return Err(io::Error::other(
                "deferred O1 physical identity changed before binding preflight",
            ));
        }
        let mut after = before;
        after.reservation = FramePresentationReservation::Fixed(target);

        // Preflight every current owner before any of them changes. The commit
        // operations below only apply these prepared snapshots and cannot
        // return a partial transition.
        let transaction_binding = output_transactions
            .prepare_deferred_o1_binding(transaction_id, target)
            .map_err(io::Error::other)?;
        let swapchain_binding = swapchain.prepare_deferred_o1_binding_commit(
            before,
            transaction_id,
            target,
            submit_window,
        )?;
        let pacing_binding = frame_pacing
            .as_deref()
            .map(|pacing| {
                pacing.prepare_unsubmitted_physical_metadata_rebase(
                    before,
                    after,
                    advanced_intervals,
                )
            })
            .transpose()
            .map_err(io::Error::other)?;
        let scheduler_binding = frame_scheduler
            .as_deref()
            .map(|scheduler| scheduler.prepare_ready_target_metadata_rebase(None, Some(target)))
            .transpose()
            .map_err(io::Error::other)?;

        output_transactions.commit_prepared_deferred_o1_binding(transaction_binding);
        swapchain.commit_prepared_deferred_o1_binding(swapchain_binding);
        if let (Some(frame_pacing), Some(pacing_binding)) =
            (frame_pacing.as_deref_mut(), pacing_binding)
        {
            frame_pacing.commit_unsubmitted_physical_metadata_rebase(pacing_binding);
        }
        if let (Some(frame_scheduler), Some(scheduler_binding)) =
            (frame_scheduler.as_deref_mut(), scheduler_binding)
        {
            frame_scheduler.commit_ready_target_metadata_rebase(scheduler_binding);
        }
        let bound_committed_at = monotonic_now_ns().ok().map(MonotonicTimestampNs::new);
        let timing_evidence_attached = swapchain.record_deferred_o1_binding_timing_evidence(
            before,
            DeferredO1BindingTimingEvidence {
                origin,
                authority_observed_at,
                bound_committed_at,
            },
        );
        debug_assert!(
            timing_evidence_attached,
            "deferred O1 timing evidence failed to attach after binding committed"
        );
        Ok(DeferredO1BindingResult::Bound { advanced_intervals })
    }
}
