use super::*;
use crate::native::presentation_deadline::MonotonicTimestampNs;
use wayland_server::backend::protocol::ProtocolError;

#[derive(Debug, Clone, Copy)]
pub struct PreparedDirectFrameBatch {
    pub(crate) frame_id: u64,
    pub(crate) batch_id: CompositorFrameBatchId,
    pub(crate) direct_surface_id: u32,
    pub(crate) direct_lineage: Option<(u64, SurfaceCommitSequence)>,
}

impl OwnCompositorServer {
    pub fn fullscreen_owner_commit_receipt_ns(&self, root: u32, sequence: u64) -> Option<u64> {
        self.state
            .fullscreen_owner_commit_receipt_ns(root, sequence)
    }

    pub fn popup_surface_ids(&self) -> &[u32] {
        self.state.active_scene_popup_surface_ids()
    }

    pub(super) fn kill_pending_resource_exhaustion_clients(&mut self) {
        let handle = self.display.handle();
        for pending in self.state.take_client_resource_exhaustions() {
            let client_id = pending.client.id();
            let peer_pid = pending
                .client
                .get_data::<crate::compositor::server::TyphonClientData>()
                .and_then(|data| data.client_pids.lock().ok()?.get(&client_id).copied());
            eprintln!(
                "oblivion-one compositor: client_resource_exhaustion client={client_id:?} pid={peer_pid:?} reason={}",
                pending.message,
            );
            self.state.mark_client_terminal(client_id);
            pending.client.kill(
                &handle,
                ProtocolError {
                    code: 2,
                    object_id: 1,
                    object_interface: "wl_display".to_string(),
                    message: pending.message.to_string(),
                },
            );
        }
    }

    /// Earliest monotonic wake at which an ordered surface transaction can
    /// change pacing readiness.  Native output folds this into its existing
    /// deadline arbitration.
    #[doc(hidden)]
    pub fn has_surface_pacing_work(&self) -> bool {
        self.state.has_surface_pacing_work()
    }

    #[doc(hidden)]
    pub fn next_surface_pacing_deadline_ns(&self) -> Option<u64> {
        // The agent's release and roused windows share the pacing timer: they
        // are rare, and the native loop already wakes for it.
        [
            self.state.next_surface_pacing_deadline_ns(),
            self.state.agent_next_deadline_ns(),
            self.state.roused.deadline_ns(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    #[doc(hidden)]
    pub fn next_commit_timing_planning_deadline_ns(&self) -> Option<u64> {
        self.state.next_commit_timing_planning_deadline_ns()
    }

    #[doc(hidden)]
    pub fn has_surface_pacing_readiness_pending(&self) -> bool {
        self.state.surface_pacing_readiness_pending()
    }

    #[doc(hidden)]
    pub fn surface_pacing_readiness_generation(&self) -> u64 {
        self.state.surface_pacing_readiness_generation()
    }

    #[doc(hidden)]
    pub fn has_pending_commit_timing_planning(&self) -> bool {
        self.state.has_pending_commit_timing_planning()
    }

    #[doc(hidden)]
    pub fn commit_timing_planning_generation(&self) -> u64 {
        self.state.commit_timing_planning_generation()
    }

    /// Earliest monotonic Commit Timing lower bound still held by an ordered
    /// surface transaction.  Native output uses this to select a refresh
    /// target before the transaction becomes publishable.
    #[doc(hidden)]
    pub fn next_commit_timing_deadline_ns(&self) -> Option<u64> {
        self.state.next_commit_timing_deadline_ns()
    }

    #[doc(hidden)]
    pub fn commit_timing_planning_candidates(&mut self) -> Vec<CommitTimingPlanningCandidate> {
        self.state.commit_timing_planning_candidates()
    }

    #[doc(hidden)]
    pub fn has_pending_commit_timing(&self) -> bool {
        self.state.has_pending_commit_timing()
    }

    #[doc(hidden)]
    pub fn arm_commit_timing_target(
        &mut self,
        candidate: CommitTimingPlanningCandidate,
        selected_monotonic_presentation_time: MonotonicTimestampNs,
        release_for_render_at: MonotonicTimestampNs,
        selected_sequence: u64,
        clock_generation: u64,
    ) -> bool {
        self.state.arm_commit_timing_target(CommitTimingReadiness {
            transaction_id: candidate.transaction_id,
            requested_not_before: candidate.requested_not_before,
            selected_monotonic_presentation_time,
            release_for_render_at,
            selected_sequence,
            clock_generation,
            clock_mapping: candidate.clock_mapping,
        })
    }

    #[doc(hidden)]
    pub fn invalidate_commit_timing_targets(&mut self) {
        self.state.invalidate_pending_commit_timing_targets();
    }

    #[doc(hidden)]
    pub fn commit_timing_submission_is_safe_for_batch(
        &mut self,
        batch_id: CompositorFrameBatchId,
        planned_monotonic_presentation_time: MonotonicTimestampNs,
        clock_generation: u64,
    ) -> bool {
        self.state.commit_timing_submission_is_safe_for_batch(
            batch_id,
            planned_monotonic_presentation_time,
            clock_generation,
        )
    }

    #[doc(hidden)]
    pub fn frame_batch_has_commit_timing_claims(&self, batch_id: CompositorFrameBatchId) -> bool {
        self.state.frame_batch_has_commit_timing_claims(batch_id)
    }

    #[doc(hidden)]
    pub fn has_active_commit_timing_ownership(&self) -> bool {
        self.state.has_active_commit_timing_ownership()
    }

    /// Re-evaluate ordered FIFO/timing constraints after a native wake.  This
    /// publishes work through the normal surface-tree path; it does not render
    /// or submit anything itself.  The return value reports an active-scene
    /// visual handoff for the native scheduler.
    #[doc(hidden)]
    pub fn progress_surface_pacing(&mut self, now_ns: u64) -> Result<bool, CompositorError> {
        let mut visual_work = self.state.agent_tick(now_ns);
        self.state.settle_roused_windows(now_ns);
        visual_work |= self.state.progress_surface_pacing(now_ns);
        self.flush_wayland_clients()?;
        Ok(visual_work)
    }

    #[doc(hidden)]
    /// Makes `output_id` the presenting output: its prepared/submitted frame
    /// batch slots become the ones every frame-batch call below operates on,
    /// and frame callbacks are captured only for surfaces it owns.
    pub fn enter_output_presentation(&mut self, output_id: OutputId) {
        self.state.enter_output_presentation(output_id);
    }

    /// Logical layout rectangle of the head being presented, or `None` while
    /// a single logical output shows the whole scene.
    pub fn presenting_output_viewport(&self) -> Option<(i32, i32, i32, i32)> {
        self.state.presenting_output_viewport()
    }

    /// Output the head being presented shows: the native output unless a
    /// secondary head entered its presentation.
    pub fn presenting_output_id(&self) -> Option<OutputId> {
        self.state
            .presenting_output
            .or(self.state.native_output_id())
    }

    pub fn has_prepared_frame_batch(&self) -> bool {
        self.state.legacy_prepared_frame_batch.is_some()
    }

    #[doc(hidden)]
    pub fn prepared_frame_batch_id(&self) -> Option<CompositorFrameBatchId> {
        self.state.legacy_prepared_frame_batch
    }

    #[doc(hidden)]
    pub fn prepared_frame_id(&self) -> Option<u64> {
        self.state
            .legacy_prepared_frame_batch
            .and_then(|batch_id| self.state.frame_batches.get(&batch_id))
            .map(|batch| batch.frame_id)
    }

    #[doc(hidden)]
    pub fn frame_batch_count(&self) -> usize {
        self.state.frame_batches.len()
    }

    pub fn has_frame_batch(&self, batch_id: CompositorFrameBatchId) -> bool {
        self.state.frame_batches.contains_key(&batch_id)
    }

    pub fn prepare_terminal_callback_ownership(
        &mut self,
        batch_id: CompositorFrameBatchId,
        disposition: TerminalCallbackDisposition,
    ) -> TerminalCallbackOwnership {
        self.state
            .prepare_terminal_callback_ownership(batch_id, disposition)
    }

    pub fn prepare_direct_presented_frame_batch(
        &self,
        frame_id: u64,
        batch_id: CompositorFrameBatchId,
        direct_surface_id: u32,
    ) -> io::Result<PreparedDirectFrameBatch> {
        self.prepare_direct_presented_frame_batch_with_lineage(
            frame_id,
            batch_id,
            direct_surface_id,
            None,
        )
    }

    pub fn prepare_direct_presented_frame_batch_with_lineage(
        &self,
        frame_id: u64,
        batch_id: CompositorFrameBatchId,
        direct_surface_id: u32,
        direct_lineage: Option<(u64, SurfaceCommitSequence)>,
    ) -> io::Result<PreparedDirectFrameBatch> {
        let batch = self
            .state
            .frame_batches
            .get(&batch_id)
            .ok_or_else(|| io::Error::other("direct pageflip frame batch is not owned"))?;
        if batch.frame_id != frame_id {
            return Err(io::Error::other(
                "direct pageflip frame batch frame identity does not match",
            ));
        }
        Ok(PreparedDirectFrameBatch {
            frame_id,
            batch_id,
            direct_surface_id,
            direct_lineage,
        })
    }

    pub fn commit_prepared_direct_presented_frame_batch(
        &mut self,
        prepared: PreparedDirectFrameBatch,
        presentation: FramePresentation,
    ) {
        self.state
            .complete_direct_presented_frame_batch_with_lineage(
                prepared.frame_id,
                prepared.batch_id,
                prepared.direct_surface_id,
                prepared.direct_lineage,
                presentation,
            );
        let _ = self.flush_wire_clients();
    }

    #[doc(hidden)]
    pub fn has_submitted_frame_batch(&self) -> bool {
        self.state.has_submitted_frame_batch()
    }

    /// Settle the batch captured immediately before a legacy paint/present
    /// terminal path. This deliberately does not consume an older submitted
    /// batch that is still owned by a pageflip.
    pub fn finish_prepared_frame(&mut self) {
        let batch_id = self
            .state
            .legacy_prepared_frame_batch
            .expect("no prepared compositor frame batch exists");
        let Ok(presentation) = FramePresentation::software_now(self.state.presentation_clock)
        else {
            self.state.complete_frame_batch_after_safe_abandonment(
                batch_id,
                FrameBatchDiscardReason::OutputDestroyed,
            );
            let _ = self.flush_wire_clients();
            return;
        };
        self.state.mark_frame_callbacks_rendered(batch_id);
        self.state
            .complete_frame_callbacks_after_admission(batch_id, FrameCallbackAdmission::Immediate);
        let frame_id = self
            .state
            .frame_batches
            .get(&batch_id)
            .expect("prepared compositor frame batch disappeared")
            .frame_id;
        self.state
            .complete_presented_frame_batch(frame_id, batch_id, presentation);
        let _ = self.flush_wire_clients();
    }

    pub fn finish_immediate_frame_batch(
        &mut self,
        batch_id: CompositorFrameBatchId,
    ) -> io::Result<()> {
        self.finish_immediate_frame_batch_with(batch_id, FramePresentation::software_now)
    }

    #[doc(hidden)]
    pub fn finish_immediate_frame_batch_with<F>(
        &mut self,
        batch_id: CompositorFrameBatchId,
        software_now: F,
    ) -> io::Result<()>
    where
        F: FnOnce(PresentationClock) -> io::Result<FramePresentation>,
    {
        if self.state.legacy_prepared_frame_batch != Some(batch_id) {
            return Err(io::Error::other(
                "immediate presentation batch is not the prepared output batch",
            ));
        }
        let presentation = match software_now(self.state.presentation_clock) {
            Ok(presentation) => presentation,
            Err(error) => {
                self.state.complete_frame_batch_after_safe_abandonment(
                    batch_id,
                    FrameBatchDiscardReason::OutputDestroyed,
                );
                let _ = self.flush_wire_clients();
                return Err(error);
            }
        };
        self.state.mark_frame_callbacks_rendered(batch_id);
        self.state
            .complete_frame_callbacks_after_admission(batch_id, FrameCallbackAdmission::Immediate);
        let frame_id = self
            .state
            .frame_batches
            .get(&batch_id)
            .ok_or_else(|| io::Error::other("immediate presentation batch disappeared"))?
            .frame_id;
        self.state
            .complete_presented_frame_batch(frame_id, batch_id, presentation);
        let _ = self.flush_wire_clients();
        Ok(())
    }

    pub fn finish_presented_frame_batch(
        &mut self,
        batch_id: CompositorFrameBatchId,
        presentation: FramePresentation,
    ) -> io::Result<()> {
        if self.state.legacy_prepared_frame_batch != Some(batch_id)
            && self.state.legacy_submitted_frame_batch != Some(batch_id)
        {
            return Err(io::Error::other(
                "presented batch is not owned by the compatibility output path",
            ));
        }
        let frame_id = self
            .state
            .frame_batches
            .get(&batch_id)
            .ok_or_else(|| io::Error::other("presented compositor frame batch disappeared"))?
            .frame_id;
        self.state
            .complete_presented_frame_batch(frame_id, batch_id, presentation);
        let _ = self.flush_wire_clients();
        Ok(())
    }

    pub fn capture_frame_callbacks_for_render(&mut self) {
        self.state.capture_frame_callbacks_for_render();
    }

    #[doc(hidden)]
    pub fn test_queue_visible_frame_callback(
        &mut self,
        surface_id: u32,
    ) -> (wl_callback::WlCallback, std::os::unix::net::UnixStream) {
        let (server_end, peer) =
            std::os::unix::net::UnixStream::pair().expect("test callback client socket");
        let mut display_handle = self.display.handle();
        let client = display_handle
            .insert_client(server_end, std::sync::Arc::new(()))
            .expect("insert test callback client");
        let callback = client
            .create_resource::<wl_callback::WlCallback, (), CompositorState>(&display_handle, 1, ())
            .expect("test callback resource");
        self.state
            .queue_frame_callbacks_for_surface(surface_id, vec![callback.clone()]);
        (callback, peer)
    }

    pub fn capture_frame_callbacks_for_render_with_presentation_samples(
        &mut self,
        presentation_samples: impl IntoIterator<Item = SurfacePresentationCommitKey>,
    ) {
        self.state
            .capture_frame_callbacks_for_render_with_presentation_samples(presentation_samples);
    }

    #[doc(hidden)]
    pub fn mark_frame_callbacks_rendered(&mut self, batch_id: CompositorFrameBatchId) {
        self.state.mark_frame_callbacks_rendered(batch_id);
        let _ = self.flush_wire_clients();
    }

    /// Admit callbacks after a rendered frame has acquired its bounded output READY slot.
    ///
    /// Chromium waits for this hint before submitting its next buffer. Waiting
    /// for the KMS lane here serializes that work behind the previous output
    /// frame. Presentation feedback and buffer releases remain owned by the
    /// batch until their separate completion events.
    pub fn admit_rendered_frame_callbacks(&mut self, batch_id: CompositorFrameBatchId) {
        self.state.mark_frame_callbacks_rendered(batch_id);
        self.complete_frame_callbacks_after_admission(batch_id, FrameCallbackAdmission::Ready);
    }

    #[doc(hidden)]
    pub fn complete_frame_callbacks_after_admission(
        &mut self,
        batch_id: CompositorFrameBatchId,
        admission: FrameCallbackAdmission,
    ) {
        self.state
            .complete_frame_callbacks_after_admission(batch_id, admission);
        self.trace_surface_pipeline_active_surfaces(
            SurfacePipelineEvent::FrameCallbacksAdmitted,
            Some(batch_id.get()),
            None,
            None,
            None,
        );
        let _ = self.flush_wire_clients();
    }

    #[doc(hidden)]
    pub fn note_frame_callback_admission_failure(&mut self, batch_id: CompositorFrameBatchId) {
        self.state.note_frame_callback_admission_failure(batch_id);
    }

    pub fn note_frame_callbacks_deferred_ready(&mut self, batch_id: CompositorFrameBatchId) {
        self.state.note_frame_callbacks_deferred_ready(batch_id);
        self.trace_surface_pipeline_active_surfaces(
            SurfacePipelineEvent::FrameCallbacksDeferred,
            Some(batch_id.get()),
            None,
            None,
            None,
        );
    }

    #[doc(hidden)]
    pub fn complete_direct_frame_callbacks_after_admission(
        &mut self,
        batch_id: CompositorFrameBatchId,
    ) {
        self.state
            .complete_direct_frame_callbacks_after_admission(batch_id);
        self.trace_surface_pipeline_active_surfaces(
            SurfacePipelineEvent::FrameCallbacksAdmitted,
            Some(batch_id.get()),
            None,
            None,
            None,
        );
        let _ = self.flush_wire_clients();
    }

    #[doc(hidden)]
    pub fn complete_no_visual_change_frame_batch(&mut self, batch_id: CompositorFrameBatchId) {
        self.state.complete_no_visual_change_frame_batch(batch_id);
        let _ = self.flush_wire_clients();
    }

    pub fn settle_no_visual_change_work(
        &mut self,
        surface_damage: Option<SurfaceDamagePresentation>,
        owns_frame_batch: bool,
    ) -> bool {
        let completed = self
            .state
            .settle_no_visual_change_work(surface_damage, owns_frame_batch);
        if completed {
            let _ = self.flush_wire_clients();
        }
        completed
    }

    #[doc(hidden)]
    pub fn mark_frame_callbacks_rendered_for_prepared(&mut self) {
        let batch_id = self
            .state
            .legacy_prepared_frame_batch
            .expect("no prepared compositor frame batch exists");
        self.mark_frame_callbacks_rendered(batch_id);
    }

    #[doc(hidden)]
    pub fn restore_prepared_frame_batch_after_render_failure(&mut self) {
        let batch_id = self
            .state
            .legacy_prepared_frame_batch
            .expect("no prepared compositor frame batch exists");
        self.restore_frame_batch_after_render_failure(batch_id);
    }

    #[doc(hidden)]
    pub fn take_frame_batch_for_render(&mut self, frame_id: u64) -> CompositorFrameBatchId {
        self.state.take_frame_batch_for_render(frame_id)
    }

    pub fn take_frame_batch_for_render_with_presentation_samples(
        &mut self,
        frame_id: u64,
        presentation_samples: impl IntoIterator<Item = SurfacePresentationCommitKey>,
    ) -> CompositorFrameBatchId {
        self.state
            .take_frame_batch_for_render_with_presentation_samples(frame_id, presentation_samples)
    }

    pub fn take_presentation_feedback_batch_for_samples(
        &mut self,
        presentation_samples: impl IntoIterator<Item = SurfacePresentationCommitKey>,
    ) -> Option<PresentationFeedbackBatchId> {
        self.state
            .take_presentation_feedback_batch_for_samples(presentation_samples)
    }

    pub fn restore_presentation_feedback_batch_after_failure(
        &mut self,
        batch_id: PresentationFeedbackBatchId,
    ) {
        self.state
            .restore_presentation_feedback_batch_after_failure(batch_id);
    }

    pub fn discard_presentation_feedback_batch(&mut self, batch_id: PresentationFeedbackBatchId) {
        self.state.discard_presentation_feedback_batch(batch_id);
    }

    pub fn complete_presentation_feedback_batch(
        &mut self,
        batch_id: PresentationFeedbackBatchId,
        presentation: FramePresentation,
    ) {
        self.state
            .complete_presentation_feedback_batch(batch_id, presentation);
        let _ = self.flush_wire_clients();
    }

    #[doc(hidden)]
    pub fn frame_batch_dmabuf_release_count(&self, batch_id: CompositorFrameBatchId) -> usize {
        self.state.frame_batch_dmabuf_release_count(batch_id)
    }

    #[doc(hidden)]
    pub fn pending_dmabuf_release_count(&self) -> usize {
        self.state.pending_dmabuf_release_count()
    }

    #[doc(hidden)]
    pub fn deferred_dmabuf_release_count(&self) -> usize {
        self.state.deferred_dmabuf_release_count()
    }

    pub fn retryable_deferred_dmabuf_release_count(&self) -> usize {
        self.state.retryable_deferred_dmabuf_release_count()
    }

    pub fn explicit_release_signal_retry_count(&self) -> usize {
        self.state.explicit_release_signal_retry_count()
    }

    pub fn service_explicit_release_signal_retries(
        &mut self,
    ) -> super::ExplicitReleaseSignalRetryResult {
        let result = self.state.service_explicit_release_signal_retries();
        if result.completed > 0 {
            let _ = self.flush_wire_clients();
        }
        result
    }

    #[doc(hidden)]
    pub fn transfer_deferred_dmabuf_releases_to_gpu_lease(
        &mut self,
        lease_id: DmabufGpuReleaseLeaseId,
    ) -> usize {
        self.state
            .transfer_deferred_dmabuf_releases_to_gpu_lease(lease_id)
    }

    /// Shared by every native head, including pending worker and quarantined
    /// leases. No per-output switch can hide an owner from terminal release.
    #[doc(hidden)]
    pub fn kms_buffer_owners(&self) -> &crate::native::kms_buffer_ownership::KmsBufferOwners {
        &self.state.kms_buffer_owners
    }

    /// Internal GPU allocations share the same non-reusing ID namespace
    /// as Wayland buffers, so framebuffer cache identities cannot collide.
    #[doc(hidden)]
    pub fn allocate_internal_buffer_identity(&mut self) -> Option<crate::render_backend::buffer::BufferIdentity> {
        self.state.allocate_buffer_identity()
    }

    /// Acquire a physical-use guard only for the currently published cursor
    /// attachment and its exact commit. Explicit acquire points have already
    /// passed the surface-transaction publication gate. The caller must
    /// separately capture implicit synchronization and retain the guard
    /// until every queued, submitted and presented use has retired.
    pub fn acquire_cursor_kms_buffer_use(
        &self,
        surface_id: u32,
        buffer_id: u64,
        commit_sequence: SurfaceCommitSequence,
    ) -> Option<crate::native::kms_buffer_ownership::KmsBufferUse> {
        let cursor = self.state.client_cursor_render_state()?;
        let surface = cursor.surface;
        if surface.surface_id != surface_id
            || surface.buffer_id().get() != buffer_id
            || surface.commit_sequence != commit_sequence
            || surface.dmabuf_handle().is_none()
            || self.state.active_dmabuf_buffers.get(&surface_id)
                .is_none_or(|obligation| obligation.buffer_id.get() != buffer_id)
        {
            return None;
        }
        Some(self.state.kms_buffer_owners.acquire(buffer_id))
    }

    /// Releases superseded DMA-BUFs at their last use; `scanout_holds` names
    /// buffer ids a KMS plane still holds. See
    /// `CompositorState::release_superseded_dmabufs_at_last_use`.
    #[doc(hidden)]
    pub fn release_superseded_dmabufs_at_last_use(
        &mut self,
        scanout_holds: impl Fn(u64) -> bool,
    ) -> usize {
        self.state
            .release_superseded_dmabufs_at_last_use(|buffer_id| scanout_holds(buffer_id.get()))
    }

    #[doc(hidden)]
    pub fn transfer_frame_batch_dmabuf_releases_to_gpu_lease(
        &mut self,
        batch_id: CompositorFrameBatchId,
        lease_id: DmabufGpuReleaseLeaseId,
    ) -> usize {
        self.state
            .transfer_frame_batch_dmabuf_releases_to_gpu_lease(batch_id, lease_id)
    }

    #[doc(hidden)]
    pub fn transfer_frame_batch_dmabuf_releases_to_pending_gpu_lease(
        &mut self,
        batch_id: CompositorFrameBatchId,
        lease_id: DmabufGpuReleaseLeaseId,
    ) -> usize {
        self.state
            .transfer_frame_batch_dmabuf_releases_to_pending_gpu_lease(batch_id, lease_id)
    }

    #[doc(hidden)]
    pub fn requeue_dmabuf_gpu_release_lease(&mut self, lease_id: DmabufGpuReleaseLeaseId) -> usize {
        self.state.requeue_dmabuf_gpu_release_lease(lease_id)
    }

    #[doc(hidden)]
    pub fn complete_dmabuf_gpu_release_lease(
        &mut self,
        lease_id: DmabufGpuReleaseLeaseId,
    ) -> usize {
        let completed = self.state.complete_dmabuf_gpu_release_lease(lease_id);
        if completed > 0 {
            let _ = self.flush_wire_clients();
        }
        completed
    }

    #[cfg(test)]
    pub(crate) fn test_frame_callback_pacing_is_completed(
        &self,
        batch_id: CompositorFrameBatchId,
    ) -> bool {
        self.state
            .frame_batches
            .get(&batch_id)
            .is_some_and(|batch| {
                matches!(
                    batch.callback_pacing_state,
                    crate::compositor::frame_batch::FrameCallbackPacingState::Completed
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::net::UnixStream,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    use wayland_server::{
        Client,
        backend::{ClientData, DisconnectReason},
    };

    #[derive(Debug)]
    struct TestClientData {
        disconnected: Arc<AtomicBool>,
    }

    impl ClientData for TestClientData {
        fn disconnected(
            &self,
            _client_id: wayland_server::backend::ClientId,
            _reason: DisconnectReason,
        ) {
            self.disconnected.store(true, Ordering::SeqCst);
        }
    }

    fn test_client_surface(
        server: &mut OwnCompositorServer,
    ) -> (
        Client,
        wayland_server::protocol::wl_surface::WlSurface,
        Arc<AtomicBool>,
        UnixStream,
    ) {
        let (server_end, peer) = UnixStream::pair().expect("resource exhaustion test client");
        let disconnected = Arc::new(AtomicBool::new(false));
        let mut handle = server.display.handle();
        let client = handle
            .insert_client(
                server_end,
                Arc::new(TestClientData {
                    disconnected: disconnected.clone(),
                }),
            )
            .expect("insert resource exhaustion test client");
        let surface = server
            .state
            .test_create_unmapped_surface_resource_at_version(&client, &handle, 1);
        (client, surface, disconnected, peer)
    }

    #[test]
    fn pending_exhaustion_kills_client_after_fault_surface_destroyed() {
        let mut server = OwnCompositorServer::bind(format!(
            "typhon-resource-exhaustion-surface-destroy-{}",
            std::process::id()
        ))
        .expect("resource exhaustion test server");
        let (client, surface, disconnected, _peer) = test_client_surface(&mut server);
        let surface_id = compositor_surface_id(&surface);

        assert!(server.state.request_client_resource_exhaustion(surface_id));
        server
            .state
            .teardown_surface_resource(surface_id, SurfaceTeardownReason::ExplicitDestroy);
        assert!(server.state.surface_resource_by_id(surface_id).is_none());
        assert!(
            server
                .state
                .client_resource_exhaustion_pending(&client.id())
        );
        assert_eq!(server.state.pending_client_resource_exhaustions.len(), 1);
        assert_eq!(
            server.state.pending_client_resource_exhaustions[0]
                .client
                .id(),
            client.id()
        );
        assert_eq!(
            server.state.pending_client_resource_exhaustions[0]._evidence_surface_id,
            Some(surface_id)
        );

        server.kill_pending_resource_exhaustion_clients();

        assert!(disconnected.load(Ordering::SeqCst));
        assert!(
            !server
                .state
                .client_resource_exhaustion_pending(&client.id())
        );
    }

    #[test]
    fn resource_exhaustion_kills_only_the_client_that_triggered_it() {
        let mut server = OwnCompositorServer::bind(format!(
            "typhon-resource-exhaustion-isolation-{}",
            std::process::id()
        ))
        .expect("resource exhaustion test server");
        let (_client_a, surface_a, disconnected_a, _peer_a) = test_client_surface(&mut server);
        let (_client_b, surface_b, disconnected_b, _peer_b) = test_client_surface(&mut server);
        let surface_a_id = compositor_surface_id(&surface_a);

        assert!(
            server
                .state
                .request_client_resource_exhaustion(surface_a_id)
        );
        server
            .state
            .teardown_surface_resource(surface_a_id, SurfaceTeardownReason::ExplicitDestroy);
        server.kill_pending_resource_exhaustion_clients();

        assert!(disconnected_a.load(Ordering::SeqCst));
        assert!(!disconnected_b.load(Ordering::SeqCst));
        assert!(server.display.handle().get_client(surface_b.id()).is_ok());
    }

    #[test]
    fn one_client_has_one_pending_resource_exhaustion_record() {
        let mut server = OwnCompositorServer::bind(format!(
            "typhon-resource-exhaustion-dedup-{}",
            std::process::id()
        ))
        .expect("resource exhaustion test server");
        let (client, surface_a, _disconnected, _peer_a) = test_client_surface(&mut server);
        let handle = server.display.handle();
        let surface_b = server
            .state
            .test_create_unmapped_surface_resource_at_version(&client, &handle, 1);
        let surface_a_id = compositor_surface_id(&surface_a);
        let surface_b_id = compositor_surface_id(&surface_b);

        assert!(
            server
                .state
                .request_client_resource_exhaustion(surface_a_id)
        );
        assert!(
            !server
                .state
                .request_client_resource_exhaustion(surface_b_id)
        );
        assert!(
            server
                .state
                .client_resource_exhaustion_pending(&client.id())
        );
        assert_eq!(server.state.pending_client_resource_exhaustions.len(), 1);
        assert_eq!(
            server.state.pending_client_resource_exhaustions[0]
                .client
                .id(),
            client.id()
        );
        assert_eq!(
            server
                .state
                .surface_pacing_metrics
                .queue_resource_exhaustions,
            1
        );
        assert_eq!(server.state.take_client_resource_exhaustions().len(), 1);
        assert!(
            !server
                .state
                .client_resource_exhaustion_pending(&client.id())
        );
    }

    #[test]
    fn surface_pacing_service_flushes_at_its_write_side_boundary() {
        let mut server = OwnCompositorServer::bind(format!(
            "typhon-surface-pacing-flush-{}",
            std::process::id()
        ))
        .expect("surface pacing test Wayland socket");
        let before = server.wayland_flush_count_for_tests();

        assert!(!server.progress_surface_pacing(0).unwrap());

        assert_eq!(server.wayland_flush_count_for_tests(), before + 1);
    }
}
