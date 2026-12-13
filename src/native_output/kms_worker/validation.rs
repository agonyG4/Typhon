use super::super::queue::PendingBundleSnapshot;
use super::*;

pub(super) fn invalidate_queued_dependents(
    shared: &Arc<WorkerShared>,
    predecessor: KmsCommitBundleIdentity,
    reason: ValidationBaseInvalidationReason,
) {
    let (established, returned) = {
        let mut state = shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.color.owns_color() { state.color.invalidate(); }
        // Remember invalidation even when the contended publisher has not
        // yet transferred the successor. Its exact edge remains terminal.
        state.invalidated_predecessor = Some(predecessor);
        let established = state.established_base;
        // The queue is bounded to one successor. Remove in place instead of
        // rebuilding and reallocating the entire queue on invalidation.
        let returned = if state.queued.as_ref().is_some_and(|job| matches!(
            job.validation_base,
            KmsValidationBase::Predecessor(required) if required == predecessor
        )) {
            state.queued.take()
        } else {
            None
        };
        (established, returned)
    };
    if let Some(job) = returned {
        if !publish_event(
            shared,
            KmsWorkerEvent::ValidationBaseInvalidated {
                expected: job.validation_base,
                job,
                established: established.map(Box::new),
                reason,
            },
        ) {
            return;
        }
    }
    shared.wake_work();
}

impl KmsCommitWorkerHandle {
    pub(crate) fn pending_bundle_snapshot(
        &self,
        output_generation: u64,
        crtc_id: u32,
    ) -> Option<PendingBundleSnapshot> {
        self.shared
            .pending_bundle_snapshot(output_generation, crtc_id)
    }

    pub(crate) fn attachable_primary(
        &self,
        output_generation: u64,
        crtc_id: u32,
        target: oblivion_one::native::presentation_deadline::PresentationTarget,
    ) -> Option<AttachablePrimary> {
        self.shared
            .attachable_primary(output_generation, crtc_id, target)
    }

    #[cfg(test)]
    pub(crate) fn set_established_presented_base(
        &self,
        revision: crate::native_output::presentation::plane::PlaneStateRevision,
        output_generation: u64,
        crtc_id: u32,
    ) {
        self.shared
            .set_established_presented_base(revision, output_generation, crtc_id);
    }

    pub(crate) fn set_established_presented_base_for_output(
        &self,
        output_id: oblivion_one::core::OutputId,
        revision: crate::native_output::presentation::plane::PlaneStateRevision,
        output_generation: u64,
        crtc_id: u32,
    ) {
        self.shared.set_established_presented_base_for_output(
            output_id,
            revision,
            output_generation,
            crtc_id,
        );
    }

    pub(crate) fn invalidate_validation_base(
        &self,
        predecessor: KmsCommitBundleIdentity,
        reason: ValidationBaseInvalidationReason,
    ) {
        invalidate_queued_dependents(&self.shared, predecessor, reason);
    }

    #[cfg(test)]
    pub(crate) fn ack_pageflip(
        &self,
        token: PageFlipToken,
        transaction_id: OutputTransactionId,
        output_generation: u64,
    ) -> Result<(), KmsWorkerAckError> {
        let state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let lifecycle = state.lifecycle;
        let inflight_bundle = state.inflight.map(|inflight| inflight.bundle);
        drop(state);
        let Some(mut identity) = inflight_bundle else {
            if matches!(
                lifecycle,
                KmsWorkerLifecycle::ShutdownQuiescing
                    | KmsWorkerLifecycle::ShutdownAbandoning
                    | KmsWorkerLifecycle::Stopped
            ) {
                return Ok(());
            }
            return Err(KmsWorkerAckError::NoInFlightCommit);
        };
        identity.output_generation = output_generation;
        identity.token = token;
        self.ack_pageflip_identity(identity, transaction_id)
    }

    pub(crate) fn ack_pageflip_identity(
        &self,
        identity: KmsCommitBundleIdentity,
        transaction_id: OutputTransactionId,
    ) -> Result<(), KmsWorkerAckError> {
        self.ack_pageflip_identity_at(identity, transaction_id, None)
    }

    /// Only a physical timestamp in the worker's monotonic clock domain
    /// can qualify the release-tail sample. Unqualified ACKs still settle.
    pub(crate) fn ack_pageflip_identity_at(
        &self, identity: KmsCommitBundleIdentity,
        transaction_id: OutputTransactionId, presented_at_ns: Option<u64>,
    ) -> Result<(), KmsWorkerAckError> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(inflight) = state.inflight else {
            if matches!(
                state.lifecycle,
                KmsWorkerLifecycle::ShutdownQuiescing
                    | KmsWorkerLifecycle::ShutdownAbandoning
                    | KmsWorkerLifecycle::Stopped
            ) {
                return Ok(());
            }
            self.shared
                .metrics
                .duplicate_pageflip_acks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(KmsWorkerAckError::NoInFlightCommit);
        };
        if inflight.bundle.output_id != identity.output_id {
            self.shared
                .metrics
                .result_mismatches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(KmsWorkerAckError::OutputMismatch);
        }
        if inflight.token != identity.token {
            self.shared
                .metrics
                .result_mismatches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(KmsWorkerAckError::TokenMismatch);
        }
        if inflight.transaction_id != transaction_id {
            self.shared
                .metrics
                .result_mismatches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(KmsWorkerAckError::TransactionMismatch);
        }
        if inflight.output_generation != identity.output_generation {
            let predecessor = inflight.bundle;
            drop(state);
            invalidate_queued_dependents(
                &self.shared,
                predecessor,
                ValidationBaseInvalidationReason::GenerationChanged,
            );
            self.shared
                .metrics
                .result_mismatches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(KmsWorkerAckError::GenerationMismatch);
        }
        if inflight.bundle.id != identity.id
            || inflight.bundle.primary_transaction_id != identity.primary_transaction_id
            || inflight.bundle.cursor_transaction_id != identity.cursor_transaction_id
            || inflight.bundle.overlay_transaction_id != identity.overlay_transaction_id
        {
            let predecessor = inflight.bundle;
            drop(state);
            invalidate_queued_dependents(
                &self.shared,
                predecessor,
                ValidationBaseInvalidationReason::BundleMismatch,
            );
            self.shared
                .metrics
                .result_mismatches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(KmsWorkerAckError::BundleMismatch);
        }
        if inflight.bundle.crtc_id != identity.crtc_id {
            let predecessor = inflight.bundle;
            drop(state);
            invalidate_queued_dependents(
                &self.shared,
                predecessor,
                ValidationBaseInvalidationReason::BundleMismatch,
            );
            self.shared
                .metrics
                .result_mismatches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(KmsWorkerAckError::CrtcMismatch);
        }
        let ack_now_ns = monotonic_now_ns();
        let ack_delay_ns = ack_now_ns.saturating_sub(inflight.submit_returned_at_ns);
        let returned_sidecar = state
            .cursor_sidecar
            .take_must_bundle_with(inflight.transaction_id);
        if state.property_deltas_enabled {
            state.confirmed_cursor = state.pending_cursor.take();
            state.confirmed_overlays = std::mem::take(&mut state.pending_overlays);
            state.confirmed_detaches = std::mem::take(&mut state.pending_detaches);
            state.confirmed_presentation = inflight.presentation_properties.map(|values| {
                super::super::queue::ConfirmedPresentationProperties {
                    primary_geometry: inflight.primary_geometry,
                    bundle: inflight.bundle,
                    values,
                }
            });
        }
        state.color.ack(inflight.bundle);
        state.established_base = Some(EstablishedKmsBase::Bundle(inflight.bundle));
        let suppress_next_submit = matches!(
            state.lifecycle,
            KmsWorkerLifecycle::Quiescing
                | KmsWorkerLifecycle::ShutdownQuiescing
                | KmsWorkerLifecycle::ShutdownAbandoning
        );
        state.inflight = None;
        state.phase = KmsWorkerPhase::Idle;
        state.executing_primary = None;
        drop(state);
        self.shared.metrics.timing.record_pageflip_ack_delay(ack_delay_ns);
        if let Some(presented_at) = presented_at_ns.filter(|&at| at != 0 && at <= ack_now_ns) {
            // The pageflip timestamp can precede ioctl return; the release
            // tail measures from physical vblank, not ioctl completion.
            self.shared.metrics.timing.record_hol_pageflip_release_delay(ack_now_ns - presented_at);
        }
        if matches!(inflight.kind, AtomicCommitKind::PlaneDelta { .. }) {
            self.shared
                .metrics
                .cursor_pageflip_acks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else if inflight.kind.is_primary() {
            self.shared
                .metrics
                .primary_pageflip_acks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else {
            self.shared.metrics.overlay_pageflip_acks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(sidecar) = returned_sidecar
            && !publish_event(
                &self.shared,
                KmsWorkerEvent::CursorSidecarReturned {
                    sidecar,
                    reason: CursorSidecarReturnReason::RequiredPrimaryTerminal,
                },
            )
        {
            return Err(KmsWorkerAckError::NoInFlightCommit);
        }
        if suppress_next_submit {
            self.shared
                .metrics
                .shutdown_ack_suppressed_next_submit
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.shared.wake_work();
        } else {
            self.shared.wake_work();
        }
        Ok(())
    }
}
