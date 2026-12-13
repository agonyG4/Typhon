use super::*;

impl AtomicOutputSwapchain {
    #[cfg(test)]
    fn default_output_id() -> OutputId {
        OutputId::from_raw(1).expect("single native output identity is nonzero")
    }

    #[cfg(test)]
    pub(crate) fn from_presented_slots(
        slots: OutputSlotSet,
        current: OutputSlotId,
        pool_generation: u64,
    ) -> io::Result<Self> {
        Self::from_presented_slots_for_output(
            Self::default_output_id(),
            slots,
            current,
            pool_generation,
        )
    }

    pub(crate) fn from_presented_slots_for_output(
        output_id: OutputId,
        slots: OutputSlotSet,
        current: OutputSlotId,
        pool_generation: u64,
    ) -> io::Result<Self> {
        OutputSlotOwnership::from_presented_slots(slots, Some(current))?;
        Ok(Self {
            output_id,
            slots,
            pool_generation,
            current,
            worker_queued: None,
            pending: None,
            ready: None,
            rendering: None,
            rendering_reservation: None,
            quarantine: None,
            suspended: std::array::from_fn(|_| None),
            next_frame_id: 1,
            presentation_serial: 0,
            current_framebuffer_id: None,
            last_presented_primary_claim: None,
            last_presented_primary_anchor: None,
            last_completed_primary_anchor: None,
            invariant_proof: Default::default(),
        })
    }

    pub(crate) fn acquire_render_slot(&mut self) -> io::Result<OutputSlotId> {
        self.acquire_render_slot_for(NativeOutputPacingMode::PredictiveTriple)
    }

    pub(crate) fn acquire_render_slot_for(
        &mut self,
        pacing_mode: NativeOutputPacingMode,
    ) -> io::Result<OutputSlotId> {
        self.acquire_render_slot_for_limit(
            u8::from(pacing_mode == NativeOutputPacingMode::PredictiveTriple) + 1,
        )
    }

    pub(crate) fn acquire_render_slot_for_limit(
        &mut self,
        future_primary_limit: u8,
    ) -> io::Result<OutputSlotId> {
        self.ensure_operational()?;
        if self.rendering.is_some() {
            return Err(io::Error::other("an output slot is already rendering"));
        }
        if self.ready.is_some() {
            return Err(io::Error::other("an output frame is already ready"));
        }
        if !self.render_credit_available(future_primary_limit) {
            return Err(io::Error::other(
                "future-primary limit cannot admit a new output slot while a primary commit is in flight",
            ));
        }
        let slot = self
            .slots
            .iter()
            .find(|slot| self.slot_is_free(*slot))
            .ok_or_else(|| io::Error::other("no explicit output slot is free"))?;
        self.rendering = Some(slot);
        Ok(slot)
    }

    pub(crate) fn acquire_render_slot_for_reservation(
        &mut self,
        future_primary_limit: u8,
        reservation: FramePresentationReservation,
    ) -> io::Result<OutputSlotId> {
        if let FramePresentationReservation::DeferredVrr(intent) = reservation {
            let expected = intent.predecessor();
            let pending_matches = self.pending_identity().is_some_and(|pending| {
                pending.frame.output_id == expected.output
                    && pending.frame.pool_generation == self.pool_generation
                    && pending.frame.transaction_id.get() == expected.transaction.get()
                    && pending.token == expected.token
                    && pending
                        .frame
                        .reservation
                        .variable()
                        .is_some_and(|v| v.opportunity().id() == expected.opportunity)
            });
            if future_primary_limit != 2
                || self.slot_capacity() != 3
                || self.worker_queued.is_some()
                || !pending_matches
                || expected.output_generation != self.pool_generation
            {
                return Err(io::Error::other(
                    "VRR preparation does not own an exact submitted predecessor",
                ));
            }
        }
        let slot = self.acquire_render_slot_for_limit(future_primary_limit)?;
        self.rendering_reservation = Some(reservation);
        Ok(slot)
    }

    pub(crate) fn render_target_available_for(&self, pacing_mode: NativeOutputPacingMode) -> bool {
        self.render_target_available_for_limit(
            u8::from(pacing_mode == NativeOutputPacingMode::PredictiveTriple) + 1,
        )
    }

    fn split_primary_waiting_for_acceptance(&self) -> bool {
        self.worker_queued.as_ref().is_some_and(|queued| !queued.frame.scene_commit.primary_is_complete())
    }

    fn render_credit_available(&self, future_primary_limit: u8) -> bool {
        use crate::native_output::presentation::pipeline::primary_credit_available;
        let committed = u8::from(self.pending.is_some()) + u8::from(self.worker_queued.is_some());
        !self.split_primary_waiting_for_acceptance()
            && primary_credit_available(committed, future_primary_limit)
    }

    fn render_admission_open(&self, future_primary_limit: u8) -> bool {
        self.render_credit_available(future_primary_limit)
            && self.quarantine.is_none()
            && !self.has_suspended_ownership()
            && self.rendering.is_none()
            && self.ready.is_none()
    }

    pub(crate) fn render_target_available_for_limit(&self, future_primary_limit: u8) -> bool {
        self.render_admission_open(future_primary_limit)
            && self.slots.iter().any(|slot| self.slot_is_free(slot))
    }

    pub(crate) fn admissible_free_slot_count(&self, future_primary_limit: u8) -> usize {
        if self.render_admission_open(future_primary_limit) {
            self.free_slot_count()
        } else {
            0
        }
    }

    pub(crate) const fn next_frame_id(&self) -> u64 {
        self.next_frame_id
    }

    pub(crate) fn advance_external_frame_id(&mut self, frame_id: u64) -> io::Result<()> {
        if frame_id != self.next_frame_id {
            return Err(io::Error::other(
                "external frame identity does not match the output sequence",
            ));
        }
        self.next_frame_id = self
            .next_frame_id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("output frame ID overflow"))?;
        Ok(())
    }

    pub(crate) const fn pool_generation(&self) -> u64 {
        self.pool_generation
    }

    pub(crate) const fn output_id(&self) -> OutputId {
        self.output_id
    }

    pub(crate) const fn slot_capacity(&self) -> usize {
        self.slots.capacity()
    }

    pub(crate) fn cancel_render_before_gpu(&mut self, slot: OutputSlotId) -> io::Result<()> {
        if self.rendering != Some(slot) {
            return Err(io::Error::other(
                "cancelled output slot does not match active rendering ownership",
            ));
        }
        self.rendering = None;
        self.rendering_reservation = None;
        Ok(())
    }

    /// Release a rendering slot after GPU completion has been proven for an
    /// unpresented render. This must not be used before the renderer's work is
    /// complete: unlike `cancel_render_before_gpu`, GLES may have sampled
    /// client or scanout images before the render was abandoned.
    pub(crate) fn complete_unpresented_render(&mut self, slot: OutputSlotId) -> io::Result<()> {
        if self.rendering != Some(slot) {
            return Err(io::Error::other(
                "completed unpresented output slot does not match active rendering ownership",
            ));
        }
        // This transition creates no KMS ownership, advances no frame or
        // presentation serial, changes no buffer-age history, and leaves
        // ready/pending/worker ownership and fatal quarantine untouched.
        self.rendering = None;
        self.rendering_reservation = None;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn finish_render(
        &mut self,
        slot: OutputSlotId,
        render_generation: u64,
        render_fence: NativeRenderFence,
    ) -> io::Result<u64> {
        let now = MonotonicTimestampNs::new(self.next_frame_id);
        let target = PresentationTarget {
            sequence: self.next_frame_id,
            presentation_time: now,
            submit_not_before: now,
            render_start_deadline: now,
            refresh_interval: std::time::Duration::from_nanos(1),
            reason: PresentationTargetReason::ForcedValidation,
            clock_generation: self.pool_generation,
            estimated: true,
            predicted_unreachable: false,
            physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                sequence: self.next_frame_id,
                presentation_time: now,
                clock_generation: self.pool_generation,
            },
            selection_evidence: Default::default(),
        };
        static NEXT_TEST_SERVER: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let socket = format!(
            "typhon-output-swapchain-test-{}-{}",
            std::process::id(),
            NEXT_TEST_SERVER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let mut server = oblivion_one::compositor::OwnCompositorServer::bind(socket)
            .expect("test frame ownership server should bind");
        let protocol_batch_id = server.take_frame_batch_for_render(self.next_frame_id);
        self.finish_render_owned(RenderedOutputFrame {
            overlay_plan: None,
            output_id: self.output_id,
            id: self.next_frame_id,
            transaction_id: OutputTransactionId::new(
                NonZeroU64::new(self.next_frame_id).expect("test transaction ID is nonzero"),
            ),
            slot,
            framebuffer_id: FramebufferId::new(42).expect("test framebuffer ID is nonzero"),
            render_generation,
            pool_generation: self.pool_generation,
            reservation: FramePresentationReservation::Fixed(target),
            presentation_timing: KmsPresentationTiming::Fixed(KmsSubmitWindow::try_new(
                target.presentation_time.get(),
                target.submit_not_before().get(),
                0,
                0,
            )
            .expect("test output frame has a reachable submit window")),
            render_fence,
            fence_timing_evidence: None,
            scene_commit: EglSceneFrameCommit::empty_for_test(),
            surface_damage: SurfaceDamagePresentation::default(),
            protocol_batch_id,
            composite_started_at: now,
            rendered_at: now,
            deferred_o1_binding_timing: None,
            client_commit_ns: None,
            callback_reaction_ns: None,
            callback_admission_ns: None,
            callback_surface_id: None,
            hardware_cursor_surface_id: None,
            cpu_prepass_duration_ns: 0,
            cpu_encode_duration_ns: 0,
            frozen_cursor_plan: FrozenPrimaryCursorPlan {
                delivery: crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden,
                primary_presentation:
                    crate::native_output::presentation::plane::FrozenPrimaryCursorPresentation::Preserve,
                cursor_test_policy:
                    crate::native_output::presentation::plane::FrozenCursorTestPolicy::Skip,
            },
            frozen_cursor_plane_owner: None,
            frozen_cursor_trace_reveal: None,
            o1_admission: None,
        })
    }

    pub(crate) fn finish_render_owned(&mut self, frame: RenderedOutputFrame) -> io::Result<u64> {
        self.ensure_operational()?;
        if !frame.scene_commit.primary_is_complete()
            && !frame.overlay_plan.as_ref().is_some_and(|plan|
                plan.required_coverage_matches(OutputFrameIdentitySnapshot::from(&frame), frame.scene_commit.primary_coverage()))
        {
            return Err(io::Error::other("split primary requires inseparable KMS overlay ownership"));
        }
        if self.rendering != Some(frame.slot) {
            return Err(io::Error::other(
                "finished output slot does not match active rendering ownership",
            ));
        }
        if self.ready.is_some() {
            return Err(io::Error::other("an output frame is already ready"));
        }
        if frame.id != self.next_frame_id || frame.pool_generation != self.pool_generation {
            return Err(io::Error::other(
                "rendered output frame identity does not match the swapchain",
            ));
        }
        if frame.output_id != self.output_id {
            return Err(io::Error::other(
                "rendered output frame belongs to another logical output",
            ));
        }
        if let Some(reservation) = self.rendering_reservation
            && !frame.reservation.is_deferred_o1()
            && reservation != frame.reservation
        {
            return Err(io::Error::other(
                "rendered output frame changed its prepared presentation reservation",
            ));
        }
        if matches!(
            frame.reservation,
            FramePresentationReservation::DeferredVrr(_)
        ) && self.rendering_reservation != Some(frame.reservation)
        {
            return Err(io::Error::other(
                "deferred VRR frame has no matching render admission",
            ));
        }
        frame.validate_presentation_domain()?;
        if !frame.reservation.is_deferred_o1() {
            self.validate_later_primary_reservation(frame.reservation)?;
        }
        let frame_id = frame.id;
        let next_frame_id = self
            .next_frame_id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("output frame ID overflow"))?;
        self.next_frame_id = next_frame_id;
        self.rendering = None;
        self.rendering_reservation = None;
        self.ready = Some(frame);
        Ok(frame_id)
    }

    pub(crate) fn ready_cursor_plan(&self) -> Option<FrozenPrimaryCursorPlan> {
        self.ready.as_ref().map(|frame| frame.frozen_cursor_plan)
    }

    pub(crate) fn ready_cursor_plane_owner(&self) -> Option<&FrozenCursorPlaneOwner> {
        self.ready
            .as_ref()
            .and_then(|frame| frame.frozen_cursor_plane_owner.as_ref())
    }

    pub(crate) fn ready_cursor_trace_reveal(&self) -> Option<CursorRevealTraceSnapshot> {
        self.ready
            .as_ref()
            .and_then(|frame| frame.frozen_cursor_trace_reveal)
    }

    #[cfg(test)]
    pub(crate) fn set_ready_cursor_trace_reveal_for_test(
        &mut self,
        snapshot: Option<CursorRevealTraceSnapshot>,
    ) -> io::Result<()> {
        self.ready
            .as_mut()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?
            .frozen_cursor_trace_reveal = snapshot;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn prepare_ready_for_test(
        &mut self,
        slot: OutputSlotId,
        render_fence: NativeRenderFence,
        frozen_cursor_plan: FrozenPrimaryCursorPlan,
        frozen_cursor_plane_owner: Option<FrozenCursorPlaneOwner>,
    ) -> io::Result<()> {
        self.ensure_operational()?;
        if self.rendering != Some(slot) || self.ready.is_some() {
            return Err(io::Error::other("test ready frame ownership mismatch"));
        }
        let now = MonotonicTimestampNs::new(self.next_frame_id);
        let frame_id = self.next_frame_id;
        self.next_frame_id = self
            .next_frame_id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("test output frame ID overflow"))?;
        self.rendering = None;
        self.rendering_reservation = None;
        self.ready = Some(RenderedOutputFrame {
            overlay_plan: None,
            output_id: self.output_id,
            id: frame_id,
            transaction_id: OutputTransactionId::new(
                std::num::NonZeroU64::new(frame_id).expect("test transaction ID is nonzero"),
            ),
            slot,
            framebuffer_id: FramebufferId::new(42).expect("test framebuffer ID is nonzero"),
            render_generation: 1,
            pool_generation: self.pool_generation,
            reservation: FramePresentationReservation::Fixed(PresentationTarget {
                sequence: frame_id,
                presentation_time: now,
                submit_not_before: now,
                render_start_deadline: now,
                refresh_interval: std::time::Duration::from_nanos(1),
                reason: PresentationTargetReason::ForcedValidation,
                clock_generation: self.pool_generation,
                estimated: true,
                predicted_unreachable: false,
                physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                    sequence: frame_id,
                    presentation_time: now,
                    clock_generation: self.pool_generation,
                },
                selection_evidence: Default::default(),
            }),
            presentation_timing: KmsPresentationTiming::Fixed(
                KmsSubmitWindow::try_new(now.get(), now.get(), 0, 0)
                    .expect("test ready frame has a reachable submit window"),
            ),
            render_fence,
            fence_timing_evidence: None,
            scene_commit: EglSceneFrameCommit::empty_for_test(),
            surface_damage: SurfaceDamagePresentation::default(),
            protocol_batch_id: CompositorFrameBatchId::new(
                std::num::NonZeroU64::new(frame_id).expect("test batch ID is nonzero"),
            ),
            composite_started_at: now,
            rendered_at: now,
            deferred_o1_binding_timing: None,
            client_commit_ns: None,
            callback_reaction_ns: None,
            callback_admission_ns: None,
            callback_surface_id: None,
            hardware_cursor_surface_id: None,
            cpu_prepass_duration_ns: 0,
            cpu_encode_duration_ns: 0,
            frozen_cursor_plan,
            frozen_cursor_plane_owner,
            frozen_cursor_trace_reveal: None,
            o1_admission: None,
        });
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_ready_variable_presentation_for_test(
        &mut self,
        reservation: crate::native_output::presentation::transaction::VariablePresentationReservation,
        presentation_timing: KmsPresentationTiming,
    ) -> io::Result<()> {
        if !matches!(presentation_timing, KmsPresentationTiming::Variable { .. }) {
            return Err(io::Error::other(
                "test Variable reservation requires Variable KMS timing",
            ));
        }
        let ready = self
            .ready
            .as_mut()
            .ok_or_else(|| io::Error::other("no rendered output frame is ready"))?;
        ready.reservation = FramePresentationReservation::Variable(reservation);
        ready.presentation_timing = presentation_timing;
        Ok(())
    }
}
