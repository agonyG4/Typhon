use super::*;

impl AtomicEglGbmScanout {
    pub(crate) fn ready_render_fence_is_signaled(&self) -> io::Result<bool> {
        self.swapchain
            .as_ref()
            .ok_or_else(|| io::Error::other("explicit output swapchain is unavailable"))?
            .ready_render_fence_is_signaled()
    }

    pub(crate) fn predict_ready_fence_completion(&self, now_ns: u64) -> Option<u64> {
        let (_, rendered) = self.swapchain().ok()?.ready_render_timestamps()?;
        self.fence_tail.predict(rendered.get(), now_ns)
    }

    /// Advertise the GPU completion deadline before handing ownership to the
    /// KMS worker. Unsupported drivers fall back to ordinary explicit sync
    /// without repeating the advisory ioctl every frame.
    pub(crate) fn hint_ready_worker_fence(&mut self, now_ns: u64) {
        use oblivion_one::native::sync_file::SyncFileDeadlineHint;
        if !self.deadline_hints_enabled {
            return;
        }
        use oblivion_one::native::sync_file::FenceReadiness;
        let prediction = self.predict_ready_fence_completion(now_ns);
        let Some((key, deadline)) = self.swapchain().ok().and_then(|swap| {
            if swap.ready_fence_scheduling_readiness().ok()? != FenceReadiness::Pending {
                return None;
            }
            let key = super::super::output_swapchain::OutputFrameKey::from(&swap.ready_identity()?);
            let deadline = swap.ready_worker_fence_deadline(now_ns, prediction)?;
            Some((key, deadline))
        }) else { return; };
        if self.last_ready_deadline_hint.is_some_and(|(old_key, old_deadline)|
            key == old_key && old_deadline <= deadline) { return; }
        let result = self.swapchain().and_then(|swap| swap.apply_ready_worker_fence_deadline(deadline, now_ns));
        match result {
            Ok(Some(SyncFileDeadlineHint::Applied)) => {
                self.counters.sync_file_deadline_hints_applied += 1;
                self.last_ready_deadline_hint = Some((key, deadline));
            }
            Ok(None) => {}
            Ok(Some(SyncFileDeadlineHint::Unsupported)) => {
                self.counters.sync_file_deadline_hints_unsupported += 1;
                self.deadline_hints_enabled = false;
            }
            Err(error) if matches!(error.raw_os_error(), Some(libc::EINTR) | Some(libc::EAGAIN)) => {
                // Transient failure is not a driver capability rejection.
                self.counters.sync_file_deadline_hints_failed += 1;
            }
            Err(error) => {
                self.counters.sync_file_deadline_hints_failed += 1;
                self.deadline_hints_enabled = false;
                eprintln!("native KMS worker sync-file deadline hints disabled: {error}");
            }
        }
    }

    pub(crate) fn ready_render_fence_fd(&self) -> Option<RawFd> {
        self.swapchain.as_ref()?.ready_render_fence_fd()
    }

    pub(crate) const fn counters(&self) -> ExplicitOutputCounters {
        self.counters
    }

    pub(crate) fn sample_pending_timing(
        &mut self,
        observed_at: MonotonicTimestampNs,
    ) -> io::Result<Option<PendingFenceTiming>> {
        let Some(frame) = self.swapchain_mut()?.pending_frame_mut() else {
            return Ok(None);
        };
        let Some(evidence) = frame.take_unaccounted_fence_timing(observed_at)? else {
            return Ok(None);
        };
        let rendered_at = frame.rendered_at;
        let timing = PendingFenceTiming {
            frame_id: frame.id,
            reservation: frame.reservation,
            presentation_timing: frame.presentation_timing,
            composite_started_at: frame.composite_started_at,
            signaled_at: evidence.signaled_at,
            quality: evidence.quality,
        };
        if timing.signaled_at >= timing.composite_started_at && rendered_at >= timing.composite_started_at {
            self.fence_tail.record(rendered_at.get(), timing.signaled_at.get(), observed_at.get(), timing.quality);
        }
        Ok(Some(timing))
    }

    pub(super) fn discard_failed_frame_resources(&mut self, frame: RenderedOutputFrame) {
        let _ = self.queue_render_control(AtomicRenderControl::DiscardRendered {
            frame: frame.scene_commit,
        });
        drop(frame.surface_damage);
    }

    pub(crate) fn promote_initial_presented(
        &mut self,
        slot: OutputSlotId,
        scene_commit: EglSceneFrameCommit,
    ) -> io::Result<()> {
        let pool = self
            .physical_pool
            .as_mut()
            .ok_or_else(|| io::Error::other("explicit output pool is unavailable"))?;
        let slots = OutputSlotSet::new([
            OutputSlotId::new(0).unwrap(),
            OutputSlotId::new(1).unwrap(),
            OutputSlotId::new(2).unwrap(),
        ])?;
        let framebuffer_id = pool.physical_slot(slot)?.framebuffer;
        let mut swapchain = AtomicOutputSwapchain::from_presented_slots_for_output(
            self.direct.output_id,
            slots,
            slot,
            pool.pool_generation(),
        )?;
        swapchain.set_current_framebuffer_id(framebuffer_id);
        self.swapchain = Some(swapchain);
        pool.physical_slot_mut(slot)?.record_presentation(0);
        let _ = self.queue_render_control(AtomicRenderControl::CommitPresented {
            frame: scene_commit,
            presented_transition_damage: OutputDamage::Full,
        });
        self.direct.inhibit_until_composited_present = false;
        Ok(())
    }

    pub(crate) fn swapchain(&self) -> io::Result<&AtomicOutputSwapchain> {
        self.swapchain
            .as_ref()
            .ok_or_else(|| io::Error::other("explicit output swapchain is not presented"))
    }

    pub(crate) fn swapchain_mut(&mut self) -> io::Result<&mut AtomicOutputSwapchain> {
        self.swapchain
            .as_mut()
            .ok_or_else(|| io::Error::other("explicit output swapchain is not presented"))
    }

    pub(crate) fn suspended_fence_fd(&self) -> io::Result<Option<std::os::fd::RawFd>> {
        self.swapchain()
            .and_then(AtomicOutputSwapchain::suspended_fence_fd)
    }

    pub(crate) fn has_suspended_output_ownership(&self) -> io::Result<bool> {
        self.swapchain()
            .map(AtomicOutputSwapchain::has_suspended_ownership)
    }

    pub(crate) fn recover_suspended_ready_if_signaled(&mut self) -> io::Result<bool> {
        if !self.has_suspended_output_ownership()? {
            return Ok(false);
        }
        let AtomicEglGbmScanout {
            swapchain,
            render_transport,
            pending_render_controls,
            render_control_epoch,
            render_control_overflowed,
            coalesced_render_control_revisions,
            peak_pending_render_control_depth,
            ..
        } = self;
        let swapchain = swapchain
            .as_mut()
            .ok_or_else(|| io::Error::other("explicit output swapchain is not presented"))?;
        swapchain.recover_suspended_frames_if_signaled(|frame| {
            let _ = queue_render_control_parts(
                render_transport,
                pending_render_controls,
                render_control_epoch,
                render_control_overflowed,
                coalesced_render_control_revisions,
                peak_pending_render_control_depth,
                AtomicRenderControl::DiscardRendered {
                    frame: frame.scene_commit,
                },
            );
            drop(frame.surface_damage);
        })
    }

    pub(crate) fn note_physical_primary_presentation(
        &mut self,
        claim: PrimaryRefreshClaim,
    ) -> io::Result<()> {
        self.swapchain_mut()?
            .note_physical_primary_presentation(claim)
    }

    pub(crate) fn revalidate_physical_primary_presentation(
        &self,
        claim: PrimaryRefreshClaim,
    ) -> io::Result<PhysicalPrimaryClaimRevalidation> {
        Ok(self
            .swapchain()?
            .revalidate_physical_primary_presentation(claim))
    }

    pub(crate) fn presented_direct_ownership(&self) -> &DirectPrimaryOwnership {
        &self.direct.ownership
    }

    pub(crate) fn has_live_direct_kms_ownership(&self) -> bool {
        let ownership = &self.direct.ownership;
        ownership.submitted.is_some()
            || ownership.presented.is_some()
            || !ownership.suspended.is_empty()
            || !self.direct.overlay_ownership.is_empty()
            // Both primary and overlay leases increment this counter before
            // worker admission and hold it through teardown/quarantine.
            || self.direct.live_lease_count.load(std::sync::atomic::Ordering::Acquire) != 0
    }

    pub(crate) fn overlay_may_hold_client_buffer(&self) -> bool {
        // Preserve the broad last-use barrier while an overlay attachment
        // may be queued in the KMS worker; terminal release also checks exact ownership.
        !self.direct.overlay_ownership.is_empty()
            || (self.direct.overlay_promotion_enabled
                && self
                    .direct
                    .live_lease_count
                    .load(std::sync::atomic::Ordering::Acquire)
                    != 0)
    }

    pub(crate) fn dmabuf_feedback(&self) -> EglGlesDmabufFeedback {
        self.dmabuf_feedback.clone()
    }

    pub(crate) const fn dmabuf_main_device(&self) -> Option<u64> {
        self.dmabuf_main_device
    }

    pub(crate) fn dmabuf_main_device_path(&self) -> Option<String> {
        self.dmabuf_main_device_path.clone()
    }

    pub(crate) fn dmabuf_egl_vendor(&self) -> &str {
        &self.dmabuf_egl_vendor
    }

    pub(crate) fn dmabuf_scanout_capabilities(&self) -> Option<DirectScanoutFeedbackCapabilities> {
        Some(self.dmabuf_scanout_capabilities.clone())
    }

    pub(crate) fn dmabuf_kms_preferred_state(&self) -> DmabufKmsPreferredState {
        self.dmabuf_kms_preferred_state
    }

    pub(crate) fn disarm_drm_cleanup(&mut self) {
        self.drm_cleanup_armed = false;
        self.direct.disarm_drm_cleanup();
        if let Some(pool) = &self.cursor_gpu_pool { pool.disarm_drm_cleanup(); }
    }

    pub(super) fn physical_slot(&self, slot: OutputSlotId) -> io::Result<&AtomicOutputSlotBacking> {
        let pool = self
            .physical_pool
            .as_ref()
            .ok_or_else(|| io::Error::other("explicit output pool is unavailable"))?;
        pool.physical_slot(slot)
    }

    pub(super) fn physical_slot_mut(
        &mut self,
        slot: OutputSlotId,
    ) -> io::Result<&mut AtomicOutputSlotBacking> {
        let pool = self
            .physical_pool
            .as_mut()
            .ok_or_else(|| io::Error::other("explicit output pool is unavailable"))?;
        pool.physical_slot_mut(slot)
    }
}
