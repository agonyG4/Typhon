use super::*;

impl AtomicOutputSwapchain {
    pub(crate) fn validate_ready_target_replacement(
        &self,
        transaction_id: OutputTransactionId,
        expected: PresentationTarget,
        replacement: PresentationTarget,
    ) -> io::Result<()> {
        let ready = self
            .ready
            .as_ref()
            .ok_or_else(|| io::Error::other("ready target replacement has no ready frame"))?;
        if ready.transaction_id != transaction_id
            || ready.reservation != FramePresentationReservation::Fixed(expected)
            || !expected.is_binding()
            || !replacement.is_binding()
        {
            return Err(io::Error::other(
                "ready target replacement identity does not match the ready frame",
            ));
        }
        if replacement.physical_claim().sequence >= expected.physical_claim().sequence
            || replacement.physical_claim().presentation_time
                >= expected.physical_claim().presentation_time
        {
            return Err(io::Error::other(
                "ready target replacement is not an earlier physical opportunity",
            ));
        }
        self.validate_later_primary_target(replacement)
    }

    pub(crate) fn replace_ready_target(
        &mut self,
        transaction_id: OutputTransactionId,
        expected: PresentationTarget,
        replacement: PresentationTarget,
        submit_window: KmsSubmitWindow,
    ) -> io::Result<()> {
        let expected_identity = self
            .ready_identity()
            .ok_or_else(|| io::Error::other("ready target replacement has no ready frame"))?;
        if expected_identity.transaction_id != transaction_id {
            return Err(io::Error::other(
                "ready target replacement identity does not match the ready frame",
            ));
        }
        let prepared = self.prepare_ready_target_replacement(
            expected_identity,
            expected,
            replacement,
            submit_window,
        )?;
        self.commit_prepared_ready_target_replacement(prepared);
        Ok(())
    }

    pub(crate) fn prepare_ready_target_replacement(
        &self,
        expected_identity: OutputFrameIdentitySnapshot,
        expected: PresentationTarget,
        replacement: PresentationTarget,
        submit_window: KmsSubmitWindow,
    ) -> io::Result<PreparedReadyTargetSwapchainReplacement> {
        if self.ready_identity() != Some(expected_identity) {
            return Err(io::Error::other(
                "ready physical identity changed before target replacement",
            ));
        }
        self.validate_ready_target_replacement(
            expected_identity.transaction_id,
            expected,
            replacement,
        )?;
        if submit_window.target_presentation_ns() != replacement.presentation_time.get() {
            return Err(io::Error::other(
                "ready target replacement submit window belongs to another target",
            ));
        }
        Ok(PreparedReadyTargetSwapchainReplacement {
            expected_identity,
            expected_target: expected,
            replacement_target: replacement,
            submit_window,
        })
    }

    pub(crate) fn commit_prepared_ready_target_replacement(
        &mut self,
        prepared: PreparedReadyTargetSwapchainReplacement,
    ) {
        let ready = self
            .ready
            .as_mut()
            .expect("preflighted READY target frame remains ready");
        debug_assert_eq!(
            OutputFrameIdentitySnapshot::from(&*ready),
            prepared.expected_identity
        );
        debug_assert_eq!(
            ready.transaction_id,
            prepared.expected_identity.transaction_id
        );
        debug_assert_eq!(
            ready.reservation,
            FramePresentationReservation::Fixed(prepared.expected_target)
        );
        ready.reservation = FramePresentationReservation::Fixed(prepared.replacement_target);
        ready.presentation_timing = KmsPresentationTiming::Fixed(prepared.submit_window);
    }

    pub(crate) fn deferred_o1_binding_failure(
        &self,
        output_generation: u64,
    ) -> Option<DeferredO1BindingFailure> {
        match self.deferred_o1_binding_readiness(output_generation) {
            DeferredO1BindingReadiness::Stale(failure) => Some(failure),
            DeferredO1BindingReadiness::NotDeferred
            | DeferredO1BindingReadiness::WaitingForPredecessor
            | DeferredO1BindingReadiness::Bindable { .. } => None,
        }
    }

    pub(crate) fn deferred_o1_binding_readiness(
        &self,
        output_generation: u64,
    ) -> DeferredO1BindingReadiness {
        // A historical last-presented mismatch is not stale while the exact
        // expected predecessor remains a live physical owner.
        let Some(ready) = self.ready.as_ref() else {
            return DeferredO1BindingReadiness::NotDeferred;
        };
        let FramePresentationReservation::DeferredO1(intent) = ready.reservation else {
            return DeferredO1BindingReadiness::NotDeferred;
        };
        if intent.output_generation != output_generation
            || intent.predecessor.pool_generation != self.pool_generation
            || intent.clock_generation != self.pool_generation
        {
            return DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::GenerationMismatch);
        }
        let live_predecessor = self.deferred_o1_predecessor();
        let Some((predecessor, actual_claim)) = self.last_presented_primary_anchor else {
            return if live_predecessor == Some(intent.predecessor) {
                DeferredO1BindingReadiness::WaitingForPredecessor
            } else {
                DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::IdentityMismatch)
            };
        };
        if intent.clock_generation != actual_claim.clock_generation {
            return DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::GenerationMismatch);
        }
        if intent.predecessor == predecessor {
            DeferredO1BindingReadiness::Bindable {
                predecessor,
                actual_claim,
            }
        } else if live_predecessor == Some(intent.predecessor) {
            DeferredO1BindingReadiness::WaitingForPredecessor
        } else {
            DeferredO1BindingReadiness::Stale(DeferredO1BindingFailure::IdentityMismatch)
        }
    }

    pub(crate) fn deferred_o1_binding_candidate(
        &self,
        output_generation: u64,
        bind_at: MonotonicTimestampNs,
    ) -> io::Result<
        Option<(
            OutputTransactionId,
            PresentationTarget,
            KmsSubmitWindow,
            u64,
        )>,
    > {
        let readiness = self.deferred_o1_binding_readiness(output_generation);
        self.deferred_o1_binding_candidate_for_readiness(readiness, bind_at)
    }

    pub(crate) fn deferred_o1_binding_candidate_for_readiness(
        &self,
        readiness: DeferredO1BindingReadiness,
        bind_at: MonotonicTimestampNs,
    ) -> io::Result<
        Option<(
            OutputTransactionId,
            PresentationTarget,
            KmsSubmitWindow,
            u64,
        )>,
    > {
        let (predecessor, actual_claim) = match readiness {
            DeferredO1BindingReadiness::NotDeferred
            | DeferredO1BindingReadiness::WaitingForPredecessor => return Ok(None),
            DeferredO1BindingReadiness::Stale(_) => {
                return Err(io::Error::other(
                    "deferred O1 predecessor identity is stale at binding",
                ));
            }
            DeferredO1BindingReadiness::Bindable {
                predecessor,
                actual_claim,
            } => (predecessor, actual_claim),
        };
        let Some(frame) = self.ready.as_ref() else {
            return Ok(None);
        };
        let FramePresentationReservation::DeferredO1(intent) = frame.reservation else {
            return Ok(None);
        };
        if intent.predecessor != predecessor {
            return Err(io::Error::other(
                "deferred O1 predecessor identity changed before binding",
            ));
        }
        let earliest_submit_ns = bind_at
            .get()
            .max(actual_claim.presentation_time.get().saturating_add(100_000));
        let earliest_submit = MonotonicTimestampNs::new(earliest_submit_ns);
        let mut claim = actual_claim
            .successor(intent.refresh_interval)
            .ok_or_else(|| io::Error::other("deferred O1 successor claim overflowed"))?;
        let original_window = frame.require_fixed_submit_window()?;
        // Keep the common one-refresh path cheap. If the earliest submit
        // already misses that window, jump directly to the first viable
        // physical successor instead of walking every missed refresh.
        if earliest_submit_ns
            > claim
                .presentation_time
                .get()
                .saturating_sub(original_window.apply_guard_ns())
        {
            let refresh_ns = u64::try_from(intent.refresh_interval.as_nanos())
                .ok()
                .filter(|interval| *interval > 0)
                .ok_or_else(|| io::Error::other("invalid deferred O1 refresh interval"))?;
            let minimum_presentation_ns = earliest_submit_ns
                .checked_add(original_window.apply_guard_ns())
                .ok_or_else(|| io::Error::other("deferred O1 feasible claim overflowed"))?;
            let extra_intervals = minimum_presentation_ns
                .saturating_sub(claim.presentation_time.get())
                .div_ceil(refresh_ns);
            let advance_ns = extra_intervals
                .checked_mul(refresh_ns)
                .ok_or_else(|| io::Error::other("deferred O1 feasible claim overflowed"))?;
            claim.sequence = claim
                .sequence
                .checked_add(extra_intervals)
                .ok_or_else(|| io::Error::other("deferred O1 feasible claim overflowed"))?;
            claim.presentation_time = MonotonicTimestampNs::new(
                claim
                    .presentation_time
                    .get()
                    .checked_add(advance_ns)
                    .ok_or_else(|| io::Error::other("deferred O1 feasible claim overflowed"))?,
            );
        }
        let target = intent.bind_target(claim, earliest_submit);
        let window = original_window
            .rebind(target.presentation_time.get(), earliest_submit_ns)
            .map_err(|_| io::Error::other("deferred O1 successor submit window is unreachable"))?;
        let advanced_intervals = claim
            .sequence
            .saturating_sub(actual_claim.sequence)
            .saturating_sub(1);
        Ok(Some((
            frame.transaction_id,
            target,
            window,
            advanced_intervals,
        )))
    }

    pub(crate) fn commit_deferred_o1_binding(
        &mut self,
        transaction_id: OutputTransactionId,
        target: PresentationTarget,
        submit_window: KmsSubmitWindow,
    ) -> io::Result<()> {
        let expected_identity = self
            .ready_identity()
            .ok_or_else(|| io::Error::other("deferred O1 frame is no longer ready"))?;
        let prepared = self.prepare_deferred_o1_binding_commit(
            expected_identity,
            transaction_id,
            target,
            submit_window,
        )?;
        self.commit_prepared_deferred_o1_binding(prepared);
        Ok(())
    }

    /// Commit both physical and protocol ownership only after the exact
    /// completed predecessor and the authoritative clock agree. No KMS work
    /// is submitted here; the ordinary READY path retains that responsibility.
    pub(crate) fn bind_ready_deferred_vrr(
        &mut self,
        ledger: &mut crate::native_output::presentation::ledger::OutputTransactionLedger,
        pacing: &mut crate::native_output::pacing::NativeFramePacing,
        scheduler: &oblivion_one::native::scheduler::NativeFrameScheduler,
        output_generation: u64,
        clock: &oblivion_one::native::presentation_deadline::PresentationDeadlinePlanner,
        now: MonotonicTimestampNs,
        adaptive_sync_still_confirmed: bool,
    ) -> io::Result<bool> {
        let Some(ready) = self.ready.as_ref() else {
            return Ok(false);
        };
        let FramePresentationReservation::DeferredVrr(intent) = ready.reservation else {
            return Ok(false);
        };
        if self.pending.is_some() || self.worker_queued.is_some() {
            return Ok(false);
        }
        let expected = intent.predecessor();
        if !adaptive_sync_still_confirmed
            || expected.output_generation != output_generation
            || self.pool_generation != output_generation
            || expected.output != self.output_id
        {
            return Err(io::Error::other("deferred VRR presentation state changed"));
        }
        let (anchor, claim) = self
            .last_presented_primary_anchor
            .ok_or_else(|| io::Error::other("deferred VRR predecessor completion missing"))?;
        if anchor.transaction_id.get() != expected.transaction.get()
            || anchor.token != expected.token
            || anchor.pool_generation != self.pool_generation
            || claim.opportunity_id() != expected.opportunity
        {
            return Err(io::Error::other(
                "deferred VRR predecessor identity changed",
            ));
        }
        let opportunity = intent
            .bind_after_pageflip(
                expected,
                claim.presentation_time,
                ready.rendered_at,
                now,
                clock,
            )
            .map_err(|error| io::Error::other(format!("deferred VRR bind rejected: {error:?}")))?;
        let reservation = crate::native_output::presentation::transaction::VariablePresentationReservation::try_new(
            opportunity, PresentationTargetReason::ReactiveDouble,
        ).ok_or_else(|| io::Error::other("deferred VRR binding has no variable window"))?.with_overlap_origin().with_overlap_context(intent.context());
        self.validate_later_primary_reservation(FramePresentationReservation::Variable(
            reservation,
        ))?;
        let id = ready.transaction_id;
        let record = ledger
            .transaction(id)
            .ok_or_else(|| io::Error::other("deferred VRR ledger owner missing"))?;
        let descriptor = record.descriptor();
        if descriptor.output_id() != ready.output_id
            || descriptor.obligations().frame_batch_id() != Some(ready.protocol_batch_id)
            || descriptor.planes().primary() != (crate::native_output::presentation::transaction::PrimaryPlaneAssignment::CompositorFramebuffer { slot: ready.slot, framebuffer_id: ready.framebuffer_id.get() })
            || descriptor.reservation() != ready.reservation
            || !matches!(descriptor.content(), crate::native_output::presentation::transaction::OutputTransactionContent::Composited {frame_id,render_generation,pool_generation,..}
                if frame_id == ready.id && render_generation == ready.render_generation && pool_generation == ready.pool_generation)
        {
            return Err(io::Error::other("deferred VRR ledger owner mismatch"));
        }
        let before = OutputFrameIdentitySnapshot::from(ready);
        let mut after = before;
        after.reservation = FramePresentationReservation::Variable(reservation);
        if !scheduler.ready_frame_queued() || scheduler.ready_target().is_some() {
            return Err(io::Error::other(
                "deferred VRR scheduler has no untimed READY owner",
            ));
        }
        let prepared = ledger
            .prepare_deferred_vrr_binding(id, intent, reservation)
            .map_err(io::Error::other)?;
        let pacing_binding = pacing
            .prepare_vrr_physical_metadata_rebase(before, after)
            .map_err(io::Error::other)?;
        // Every owner preflighted; no fallible operation after this point.
        ledger.commit_prepared_deferred_o1_binding(prepared);
        pacing.commit_vrr_physical_metadata_rebase(pacing_binding);
        let ready = self
            .ready
            .as_mut()
            .expect("preflighted VRR owner remains READY");
        ready.reservation = FramePresentationReservation::Variable(reservation);
        ready.presentation_timing = KmsPresentationTiming::variable(now.get());
        Ok(true)
    }

    pub(crate) fn prepare_deferred_o1_binding_commit(
        &self,
        expected_identity: OutputFrameIdentitySnapshot,
        transaction_id: OutputTransactionId,
        target: PresentationTarget,
        submit_window: KmsSubmitWindow,
    ) -> io::Result<PreparedDeferredO1SwapchainBinding> {
        let ready_identity = self
            .ready_identity()
            .ok_or_else(|| io::Error::other("deferred O1 frame is no longer ready"))?;
        if ready_identity != expected_identity || ready_identity.transaction_id != transaction_id {
            return Err(io::Error::other(
                "deferred O1 physical identity changed before binding",
            ));
        }
        if !matches!(
            ready_identity.reservation,
            FramePresentationReservation::DeferredO1(_)
        ) {
            return Err(io::Error::other("deferred O1 frame was already bound"));
        }
        self.validate_later_primary_target(target)?;
        Ok(PreparedDeferredO1SwapchainBinding {
            expected_identity,
            transaction_id,
            target,
            submit_window,
        })
    }

    pub(crate) fn commit_prepared_deferred_o1_binding(
        &mut self,
        prepared: PreparedDeferredO1SwapchainBinding,
    ) {
        let ready = self
            .ready
            .as_mut()
            .expect("preflighted deferred O1 frame remains ready");
        debug_assert_eq!(
            OutputFrameIdentitySnapshot::from(&*ready),
            prepared.expected_identity
        );
        debug_assert_eq!(ready.transaction_id, prepared.transaction_id);
        debug_assert!(matches!(
            ready.reservation,
            FramePresentationReservation::DeferredO1(_)
        ));
        ready.reservation = FramePresentationReservation::Fixed(prepared.target);
        ready.presentation_timing = KmsPresentationTiming::Fixed(prepared.submit_window);
    }

    pub(crate) fn record_deferred_o1_binding_timing_evidence(
        &mut self,
        expected_identity: OutputFrameIdentitySnapshot,
        evidence: DeferredO1BindingTimingEvidence,
    ) -> bool {
        let Some(ready) = self.ready.as_mut() else {
            return false;
        };
        if OutputFrameKey::from(&*ready) != OutputFrameKey::from(&expected_identity)
            || !matches!(ready.reservation, FramePresentationReservation::Fixed(_))
            || ready.deferred_o1_binding_timing.is_some()
        {
            return false;
        }
        ready.deferred_o1_binding_timing = Some(evidence);
        true
    }
}
