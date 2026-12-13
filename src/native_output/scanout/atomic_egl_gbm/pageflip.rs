use super::*;

impl AtomicEglGbmScanout {
    pub(crate) fn complete_pageflip(
        &mut self,
        token: PageFlipToken,
        // Explicit slot age is indexed by confirmed presentation serial, so
        // this transition must be prepared from actual pageflip predecessor
        // snapshots rather than the frame's render-time repair damage.
        presented_transition_damage: OutputDamage,
    ) -> io::Result<CompositedPageflipCompletion> {
        let generation = self.swapchain()?.pool_generation();
        let completed = self.swapchain_mut()?.complete_pageflip(token, generation)?;
        let mut completed_frame = completed.frame;
        let timing_result = monotonic_now_ns().and_then(|observed_at| {
            let sample = completed_frame.sample_fence_timing(MonotonicTimestampNs::new(observed_at))?;
            if let Some(evidence) = sample.filter(|evidence| !evidence.render_sample_recorded
                && evidence.signaled_at >= completed_frame.composite_started_at
                && completed_frame.rendered_at >= completed_frame.composite_started_at) {
                self.fence_tail.record(completed_frame.rendered_at.get(), evidence.signaled_at.get(),
                    observed_at, evidence.quality);
            }
            Ok(sample)
        });
        let fence_timing_accounted = timing_result
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .is_some_and(|evidence| evidence.render_sample_recorded);
        let physical_identity = OutputFrameIdentitySnapshot::from(&completed_frame);
        let RenderedOutputFrame {
            id,
            transaction_id,
            reservation,
            presentation_timing,
            scene_commit,
            surface_damage,
            protocol_batch_id,
            composite_started_at,
            rendered_at,
            deferred_o1_binding_timing,
            client_commit_ns,
            callback_reaction_ns,
            callback_admission_ns,
            callback_surface_id,
            hardware_cursor_surface_id,
            o1_admission,
            ..
        } = completed_frame;
        if reservation.is_unbound() {
            return Err(io::Error::other(
                "deferred O1 frame cannot reach pageflip completion before binding",
            ));
        }
        match (reservation, presentation_timing) {
            (
                FramePresentationReservation::Fixed(_)
                | FramePresentationReservation::DeferredO1(_),
                KmsPresentationTiming::Fixed(_),
            )
            | (FramePresentationReservation::Variable(_), KmsPresentationTiming::Variable { .. }) =>
                {}
            _ => return Err(io::Error::other("pageflip frame timing domain is invalid")),
        }
        let render_control_result =
            self.queue_render_control(AtomicRenderControl::CommitPresented {
                frame: scene_commit,
                presented_transition_damage,
            });
        let (fence_signal, timing_error) = complete_confirmed_pageflip_with_timing(
            timing_result
                .map(|sample| sample.map(|evidence| (evidence.signaled_at, evidence.quality))),
            || {
                if let Some(pool) = self.physical_pool.as_mut() {
                    pool.physical_slot_mut(completed.new_current)
                        .expect("validated pageflip slot remains in physical pool")
                        .record_presentation(completed.presentation_serial);
                }
            },
        );
        if let Err(error) = render_control_result {
            return Err(error);
        }
        if let Some(error) = timing_error {
            self.counters.render_fence_timing_unavailable += 1;
            eprintln!(
                "native render-fence timing unavailable after confirmed pageflip for frame {id}: {error}"
            );
        }
        Ok(CompositedPageflipCompletion {
            presented: PresentedOutputFrame {
                frame_id: id,
                physical_identity,
                transaction_id,
                reservation,
                presentation_timing,
                composite_started_at,
                rendered_at,
                deferred_o1_binding_timing,
                worker_queued_at: completed.worker_queued_at,
                submit_started_at: completed.submit_started_at,
                submit_returned_at: completed.submit_returned_at,
                fence_signal,
                fence_timing_accounted,
                o1_admission,
                client_commit_ns,
                callback_reaction_ns,
                callback_admission_ns,
                callback_surface_id,
                callback_surface_is_exclusive: callback_surface_id.is_some_and(|surface_id| {
                    surface_damage
                        .is_exclusive_surface_id_excluding(surface_id, hardware_cursor_surface_id)
                }),
            },
            protocol_batch_id,
            surface_damage,
        })
    }

    pub(crate) fn pending_timing_fd(&self) -> Option<RawFd> {
        self.swapchain.as_ref()?.pending_timing_fd()
    }
}
